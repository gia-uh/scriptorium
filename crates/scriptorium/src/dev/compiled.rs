use super::{
    files::{Grant, Inventory},
    frame::{self, Frame},
    http,
    identity::{self, BlockKey, SourceKey},
    print_assets,
    snapshot::{CaptureChanged, Snapshot},
    watch::Watch,
};
use data_url::DataUrl;
use scriptorium_core::{
    Execution, InterpreterInput, Options, Publication, RecordedExecution, Result, compile_edition,
    compile_recording_in_snapshot, compile_replaying_execution,
};
use scriptorium_pdf::PrintInput;
use serde_json::{Value as Json, json};
use serde_yaml::Value;
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};
use url::Url;

pub(super) struct Edition {
    pub name: String,
    jobs: std::result::Result<(PrintInput, Publication), String>,
    logical_root: PathBuf,
}

impl Edition {
    pub fn book(&self) -> std::result::Result<PrintInput, &str> {
        self.jobs
            .as_ref()
            .map(|(full, _)| full.clone())
            .map_err(String::as_str)
    }

    pub fn chapter(&self, unit: usize) -> std::result::Result<PrintInput, String> {
        let (full, publication) = self.jobs.as_ref().map_err(Clone::clone)?;
        let html = publication
            .preview_print_under(unit, &self.logical_root)
            .map_err(|error| error.to_string())?;
        Ok(PrintInput {
            html,
            ..full.clone()
        })
    }
}

pub(super) struct Unit {
    pub id: u64,
    pub title: String,
    pub frame: Frame,
    keys: Vec<Option<BlockKey>>,
    heading: Option<usize>,
    aliases: BTreeSet<String>,
    asset_ids: Vec<String>,
}

pub(super) struct AssetBody {
    pub media_type: String,
    pub bytes: Arc<[u8]>,
}

struct Assets {
    marker: String,
    bodies: Vec<AssetBody>,
    fingerprints: BTreeMap<[u8; 32], usize>,
}

impl Assets {
    fn new(marker: String) -> Self {
        Self {
            marker,
            bodies: Vec::new(),
            fingerprints: BTreeMap::new(),
        }
    }

    fn register(&mut self, media_type: &str, bytes: Vec<u8>) -> String {
        let mut digest = Sha256::new();
        digest.update(media_type);
        digest.update([0]);
        digest.update(&bytes);
        let id = self
            .fingerprints
            .entry(digest.finalize().into())
            .or_insert_with(|| {
                let id = self.bodies.len();
                self.bodies.push(AssetBody {
                    media_type: media_type.into(),
                    bytes: bytes.into(),
                });
                id
            });
        format!("{}-{id}", self.marker)
    }

    fn get(&self, id: &str) -> Option<&AssetBody> {
        let index = id
            .strip_prefix(&self.marker)?
            .strip_prefix('-')?
            .parse::<usize>()
            .ok()?;
        self.bodies.get(index)
    }
}

pub(super) struct Compiled {
    snapshot: Snapshot,
    generated: Inventory,
    print_inventory: Inventory,
    pub units: Vec<Unit>,
    pub editions: Vec<Edition>,
    pub warnings: Vec<String>,
    source_texts: BTreeMap<SourceKey, String>,
    capture_ms: u128,
    compile_ms: u128,
    cells_ms: u128,
    interpreters: Vec<InterpreterInput>,
    assets: Assets,
}

impl Compiled {
    pub fn verify(&self, project: &Path) -> Result<bool> {
        for interpreter in &self.interpreters {
            if !interpreter.matches()? {
                return Ok(false);
            }
        }
        Ok(self.snapshot.verify(project)?
            && Inventory::read(self.snapshot.working(), None)? == self.generated
            && Inventory::read(&self.snapshot.print_root(), None)? == self.print_inventory)
    }

    pub fn unit(&self, index: usize) -> Option<Json> {
        let frame = &self.units.get(index)?.frame;
        let mut html = frame.html.clone();
        let mut links = BTreeMap::new();
        for (id, destination) in &frame.links {
            if let Some((unit, anchor)) = self.resolve_link(index, destination) {
                links.insert(
                    id,
                    json!({ "unit": self.units[unit].id.to_string(), "anchor": anchor }),
                );
            } else {
                let derived = format!(" data-preview-link=\"{id}\" tabindex=\"0\" role=\"link\"");
                html = html.replace(&derived, "");
            }
        }
        Some(json!({
            "html": html,
            "blocks": frame.blocks,
            "links": links,
            "assets": self.units[index].asset_ids,
            "policy": http::child_policy(),
            "reporter": http::REPORTER,
        }))
    }

    pub fn asset(&self, id: &str) -> Option<&AssetBody> {
        self.assets.get(id)
    }

    fn resolve_link(&self, current: usize, destination: &str) -> Option<(usize, String)> {
        let (page, encoded) = destination.split_once('#').unwrap_or((destination, ""));
        let anchor = percent_encoding::percent_decode_str(encoded)
            .decode_utf8()
            .ok()?;
        let unit = if page.is_empty() {
            if self.units[current].frame.anchors.contains(anchor.as_ref()) {
                current
            } else {
                self.units
                    .iter()
                    .position(|unit| unit.frame.anchors.contains(anchor.as_ref()))?
            }
        } else {
            self.units.iter().position(|unit| {
                unit.aliases.contains(page)
                    && (anchor.is_empty() || unit.frame.anchors.contains(anchor.as_ref()))
            })?
        };
        Some((unit, anchor.into_owned()))
    }

    pub fn metrics(&self) -> Json {
        json!({
            "entries": self.snapshot.entry_count(),
            "captureMs": self.capture_ms,
            "compileMs": self.compile_ms,
            "cellsMs": self.cells_ms,
            "interpreters": self.interpreters.len(),
        })
    }

    pub fn unit_index(&self, id: u64) -> Option<usize> {
        self.units.iter().position(|unit| unit.id == id)
    }

    pub fn stabilize(&mut self, previous: Option<&Self>, sequence: &mut u64) {
        let fresh = |sequence: &mut u64| {
            let id = *sequence;
            *sequence += 1;
            id
        };
        let empty = BTreeMap::new();
        let old_keys: Vec<_> = previous
            .into_iter()
            .flat_map(|data| &data.units)
            .flat_map(|unit| unit.keys.iter().cloned())
            .collect();
        let new_keys: Vec<_> = self
            .units
            .iter()
            .flat_map(|unit| unit.keys.iter().cloned())
            .collect();
        let retained = identity::retain(
            &old_keys,
            &new_keys,
            previous.map_or(&empty, |data| &data.source_texts),
            &self.source_texts,
        );
        let old_blocks: Vec<_> = previous
            .into_iter()
            .flat_map(|data| &data.units)
            .flat_map(|unit| unit.frame.blocks.iter().map(|block| (unit.id, block)))
            .collect();
        let mut offset = 0;
        let mut taken = BTreeSet::new();
        for unit in &mut self.units {
            let owners: Vec<_> = (0..unit.keys.len())
                .map(|index| {
                    retained
                        .get(&(index + offset))
                        .map(|&previous| old_blocks[previous])
                })
                .collect();
            let suggested = if let Some(heading) = unit.heading {
                owners[heading].map(|(owner, _)| owner)
            } else {
                owners
                    .iter()
                    .flatten()
                    .map(|(owner, _)| *owner)
                    .find(|owner| !taken.contains(owner))
            };
            unit.id = suggested
                .filter(|id| taken.insert(*id))
                .unwrap_or_else(|| fresh(sequence));
            let new_ids: Vec<_> = owners
                .into_iter()
                .map(|owner| match owner {
                    Some((_, block)) => block.clone(),
                    None => format!("p{}", fresh(sequence)),
                })
                .collect();
            unit.frame.assign_blocks(new_ids);
            offset += unit.keys.len();
        }
    }

    pub fn build(
        source: &Path,
        directory: &Path,
        execution: Option<Execution>,
        watch: &Watch,
        cancellation: Arc<AtomicBool>,
    ) -> Result<Self> {
        let started = Instant::now();
        let mut snapshot = Snapshot::capture(source, directory, execution, watch)?;
        if !snapshot.verify(source.parent().ok_or("preview source has no parent")?)? {
            return Err(CaptureChanged.into());
        }
        let capture_ms = started.elapsed().as_millis();
        let mut path_count = BTreeMap::<PathBuf, usize>::new();
        let mut source_texts = BTreeMap::new();
        let mut source_keys = Vec::new();
        for source in &snapshot.input.sources {
            let path = source.path.strip_prefix(snapshot.working())?.to_owned();
            let occurrence = path_count.entry(path.clone()).or_default();
            let key = SourceKey {
                path,
                occurrence: *occurrence,
            };
            *occurrence += 1;
            source_texts.insert(key.clone(), fs::read_to_string(&source.path)?);
            source_keys.push(key);
        }
        let mut marker = [0; 16];
        getrandom::fill(&mut marker).map_err(|error| error.to_string())?;
        let marker: String = marker.iter().map(|byte| format!("{byte:02x}")).collect();

        let mode = Options::default();
        let empty_markers = BTreeMap::new();
        let (mut web, recording) = if let Some(execution) = execution {
            let mut captured = compile_recording_in_snapshot(
                snapshot.input.clone(),
                &mode,
                execution,
                Some(snapshot.original_base()),
                Some(cancellation.clone()),
                &empty_markers,
            )?;
            if execution == Execution::Frozen
                && snapshot.stage_frozen_outputs(captured.1.missing_frozen_assets(), watch)?
            {
                captured = compile_recording_in_snapshot(
                    snapshot.input.clone(),
                    &mode,
                    execution,
                    Some(snapshot.original_base()),
                    Some(cancellation),
                    &empty_markers,
                )?;
            }
            (captured.0, Some(captured.1))
        } else {
            (
                compile_edition(snapshot.input.clone(), &mode, None, &empty_markers)?,
                None,
            )
        };
        let interpreters: Vec<_> = recording
            .iter()
            .flat_map(|record| record.interpreters())
            .cloned()
            .collect();
        for interpreter in &interpreters {
            if !interpreter.executable.starts_with(snapshot.working()) {
                super::watch::coverage(super::snapshot::watch_source(
                    watch,
                    &interpreter.executable,
                ))?;
            }
        }
        web.resolve_preview_references();
        let mut warnings = snapshot.notices.clone();
        warnings.extend(web.warnings.iter().cloned());
        let assets = RefCell::new(Assets::new(marker.clone()));
        let resources = Resources {
            snapshot: &snapshot,
            root: snapshot.working(),
            base: &snapshot.input.asset_base,
            assets: &assets,
            selected: RefCell::new(BTreeSet::new()),
        };
        let divisions = web.units();
        let units: Vec<_> = web
            .preview_titles()
            .into_iter()
            .enumerate()
            .map(|(index, title)| {
                let html = web.preview_with_origins(index, &marker)?;
                let frame = frame::clean(
                    &html,
                    Some(&marker),
                    |referrer| resources.asset(resources.base, referrer),
                    |referrer| resources.stylesheet(resources.base, referrer, &[]),
                );
                let heading_id = (!web.is_deck())
                    .then(|| divisions.get(index)?.id.as_ref())
                    .flatten();
                let heading = frame.origins.iter().position(|origin| {
                    if web.is_deck() {
                        origin.kind == "h1" || origin.kind == "h2"
                    } else {
                        heading_id.is_some() && origin.id.as_ref() == heading_id
                    }
                });
                let keys = frame
                    .origins
                    .iter()
                    .map(|origin| {
                        let block = web.blocks.get(origin.block)?;
                        let lines = block.origin.as_ref()?;
                        let explicit = origin
                            .id
                            .as_ref()
                            .filter(|id| {
                                block.heading.as_ref().is_none_or(|heading| {
                                    heading.id.as_str() != id.as_str() || heading.explicit
                                })
                            })
                            .cloned();
                        Some(BlockKey {
                            source: source_keys.get(lines.occurrence)?.clone(),
                            span: lines.first_line.saturating_sub(1)
                                ..=lines.last_line.saturating_sub(1),
                            explicit,
                            kind: origin.kind.clone(),
                        })
                    })
                    .collect();
                let mut aliases = BTreeSet::new();
                if let Some(division) = divisions.get(index) {
                    if let Some(id) = &division.id {
                        aliases.insert(format!("{id}.html"));
                    } else if index == 0 {
                        aliases.insert("index.html".into());
                    }
                    if let Some(path) = division.blocks.iter().find_map(|&block| {
                        let origin = web.blocks[block].origin.as_ref()?;
                        source_keys
                            .get(origin.occurrence)?
                            .path
                            .file_stem()?
                            .to_str()
                    }) {
                        aliases.insert(format!("{path}.html"));
                    }
                }
                Ok(Unit {
                    id: 0,
                    title,
                    frame,
                    keys,
                    heading,
                    aliases,
                    asset_ids: resources.selected.take().into_iter().collect(),
                })
            })
            .collect::<Result<_>>()?;

        let definitions: Vec<_> = snapshot
            .input
            .outputs
            .iter()
            .filter_map(|(key, value)| {
                (value["format"].as_str() == Some("pdf")).then_some((key.as_str().unwrap(), value))
            })
            .collect();
        let definitions = if definitions.is_empty() {
            vec![("print", &Value::Null)]
        } else {
            definitions
        };
        let mut staging = print_assets::Stage::new(&snapshot)?;
        let editions = if units.is_empty() {
            Vec::new()
        } else {
            definitions
                .into_iter()
                .map(|(name, spec)| Edition {
                    name: name.into(),
                    logical_root: snapshot.working().to_owned(),
                    jobs: Self::print(&snapshot, spec, recording.as_ref(), &mut staging)
                        .map_err(|error| error.to_string()),
                })
                .collect()
        };
        let generated = Inventory::read(snapshot.working(), None)?;
        let print_inventory = Inventory::read(&snapshot.print_root(), None)?;
        Ok(Self {
            snapshot,
            generated,
            print_inventory,
            units,
            editions,
            warnings,
            source_texts,
            capture_ms,
            compile_ms: started.elapsed().as_millis(),
            cells_ms: recording
                .as_ref()
                .map_or(0, |record| record.elapsed().as_millis()),
            interpreters,
            assets: assets.into_inner(),
        })
    }

    fn print(
        snapshot: &Snapshot,
        spec: &Value,
        recording: Option<&RecordedExecution>,
        staging: &mut print_assets::Stage<'_>,
    ) -> Result<(PrintInput, Publication)> {
        let mut input = snapshot.input.clone();
        let (options, stylesheets) =
            crate::edition::print_options(&mut input, spec, None, Some(snapshot.working()))?;
        let (markers, _) = crate::checkpoint::prepare(&input, false)?;
        let publication = if let Some(recording) = recording {
            compile_replaying_execution(input, &options, recording, &markers)?
        } else {
            compile_edition(input, &options, None, &markers)?
        };
        let mut job = crate::edition::print_job(&publication, stylesheets, snapshot.working())?;
        staging.prepare(&mut job, &publication)?;
        Ok((job, publication))
    }
}

struct Resources<'a> {
    snapshot: &'a Snapshot,
    root: &'a Path,
    base: &'a Path,
    assets: &'a RefCell<Assets>,
    selected: RefCell<BTreeSet<String>>,
}

impl Resources<'_> {
    fn path(&self, base: &Path, reference: &str) -> Option<(PathBuf, Option<String>)> {
        let location = Url::from_directory_path(base).ok()?.join(reference).ok()?;
        let path = location.to_file_path().ok()?;
        let path = if reference.starts_with('/') && !reference.starts_with("//") {
            self.root.join(path.strip_prefix("/").ok()?)
        } else {
            path
        };
        path.strip_prefix(self.root).ok()?;
        if !self.snapshot.asset_allowed(&path)
            || reference.starts_with("file:") && !self.snapshot.asset_explicit(&path)
        {
            return None;
        }
        Some((path, location.fragment().map(str::to_owned)))
    }

    fn bytes(&self, path: &Path) -> Option<Vec<u8>> {
        Grant::Root {
            root: self.root,
            relative: path.strip_prefix(self.root).ok()?,
        }
        .bytes()
        .ok()
    }

    fn asset(&self, base: &Path, reference: &str) -> Option<String> {
        if reference
            .get(..5)
            .is_some_and(|head| head.eq_ignore_ascii_case("data:"))
        {
            let data = DataUrl::process(reference).ok()?;
            let media = data.mime_type();
            if !matches!(media.type_.as_str(), "image" | "font" | "audio" | "video") {
                return None;
            }
            let media_type = format!("{}/{}", media.type_, media.subtype);
            let (bytes, fragment) = data.decode_to_vec().ok()?;
            return Some(self.register(
                &media_type,
                bytes,
                fragment.map(|id| id.to_percent_encoded()),
            ));
        }
        let (path, fragment) = self.path(base, reference)?;
        let media = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "svg" => "image/svg+xml",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "avif" => "image/avif",
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            "otf" => "font/otf",
            "ttf" => "font/ttf",
            "mp3" => "audio/mpeg",
            "ogg" => "audio/ogg",
            "wav" => "audio/wav",
            "mp4" => "video/mp4",
            "webm" => "video/webm",
            _ => return None,
        };
        Some(self.register(media, self.bytes(&path)?, fragment))
    }

    fn register(&self, media: &str, bytes: Vec<u8>, fragment: Option<String>) -> String {
        let id = self.assets.borrow_mut().register(media, bytes);
        self.selected.borrow_mut().insert(id.clone());
        let suffix = fragment.map(|name| format!("#{name}")).unwrap_or_default();
        format!("data:,scriptorium-{id}.{suffix}")
    }

    fn stylesheet(&self, base: &Path, reference: &str, ancestors: &[PathBuf]) -> Option<String> {
        let (path, _) = self.path(base, reference)?;
        if path.extension()?.to_str()? != "css" || ancestors.contains(&path) {
            return None;
        }
        let css = String::from_utf8(self.bytes(&path)?).ok()?;
        let mut lineage = ancestors.to_vec();
        lineage.push(path.clone());
        let base = path.parent()?;
        Some(frame::clean_css(
            &css,
            &mut |url| self.asset(base, url),
            &mut |url| self.stylesheet(base, url, &lineage),
        ))
    }
}
