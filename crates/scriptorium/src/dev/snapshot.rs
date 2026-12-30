use super::{
    files::{Grant, Inventory, Observation},
    frame,
    watch::{CoverageFault, Watch, coverage},
};
use percent_encoding::percent_decode_str;
use scriptorium_core::{Execution, Input, Options, Result, discover_preview_assets};
use serde_yaml::Value;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};
use url::Url;

#[derive(Debug)]
pub(super) struct CaptureChanged;

impl std::fmt::Display for CaptureChanged {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("source changed during capture")
    }
}

impl std::error::Error for CaptureChanged {}

fn capture_error(error: io::Error) -> Box<dyn std::error::Error + Send + Sync> {
    if matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::NotFound
    ) {
        CaptureChanged.into()
    } else {
        CoverageFault(format!("Could not verify the input tree: {error}")).into()
    }
}

fn dependency_error(error: io::Error) -> Box<dyn std::error::Error + Send + Sync> {
    if error.kind() == io::ErrorKind::Interrupted {
        return CaptureChanged.into();
    }
    if error.kind() == io::ErrorKind::PermissionDenied
        || matches!(
            error.raw_os_error(),
            Some(libc::EIO | libc::ENOSPC | libc::EMFILE | libc::ENFILE)
        )
    {
        return CoverageFault(format!("Could not verify a required input: {error}")).into();
    }
    error.into()
}

struct Tree {
    original: PathBuf,
    inventory: Inventory,
}

struct Exact {
    original: PathBuf,
    observation: Observation,
}

pub(super) struct Snapshot {
    _directory: tempfile::TempDir,
    trees: Vec<Tree>,
    exact: Vec<Exact>,
    pub input: Input,
    pub notices: Vec<String>,
    sealed: PathBuf,
    working: PathBuf,
    project: PathBuf,
    stylesheets: BTreeSet<PathBuf>,
    missing: BTreeSet<PathBuf>,
    asset_grants: BTreeMap<PathBuf, String>,
    theme_roots: BTreeSet<PathBuf>,
}

/// Preserve parent components until the handle-relative grant validates
/// every preceding component. Windows PathBuf::join normalizes verbatim paths.
pub(super) fn original_join(base: &Path, path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    #[cfg(windows)]
    {
        use std::{
            ffi::OsString,
            os::windows::ffi::{OsStrExt, OsStringExt},
        };
        let name = OsString::from_wide(
            &path
                .as_os_str()
                .encode_wide()
                .map(|code| {
                    if code == u16::from(b'/') {
                        u16::from(b'\\')
                    } else {
                        code
                    }
                })
                .collect::<Vec<_>>(),
        );
        let path = Path::new(&name);
        if matches!(path.components().next(), Some(Component::Prefix(_))) {
            return verbatim(path);
        }
        let mut joined = if path.has_root() {
            base.components()
                .take(1)
                .collect::<PathBuf>()
                .into_os_string()
        } else {
            let mut joined = base.as_os_str().to_owned();
            joined.push(r"\");
            joined
        };
        joined.push(path);
        PathBuf::from(joined)
    }
    #[cfg(not(windows))]
    base.join(path)
}

fn reference_path(base: &Path, reference: &str) -> Result<Option<PathBuf>> {
    if reference.is_empty()
        || reference.starts_with('#')
        || reference.starts_with("//")
        || (Url::parse(reference).is_ok() && !native_absolute(reference))
    {
        return Ok(None);
    }
    let raw = reference.split(['?', '#']).next().unwrap();
    let decoded = percent_decode_str(raw).decode_utf8()?;
    Ok(Some(original_join(base, decoded.as_ref())))
}

fn normalized(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => {}
            _ => result.push(component),
        }
    }
    result
}

#[cfg(windows)]
fn native_absolute(reference: &str) -> bool {
    Path::new(reference).is_absolute() && !reference.starts_with(['/', '\\'])
}

#[cfg(not(windows))]
fn native_absolute(_: &str) -> bool {
    false
}

#[cfg(windows)]
fn verbatim(path: &Path) -> PathBuf {
    use std::path::Prefix;
    if matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_)))
    {
        let mut name = std::ffi::OsString::from(r"\\?\");
        name.push(path);
        PathBuf::from(name)
    } else {
        path.to_owned()
    }
}

fn mirrored(volume: &Path, path: &Path) -> io::Result<PathBuf> {
    let path = normalized(path);
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let mut parts = path.components();
        let drive = match parts.next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive.to_ascii_uppercase(),
                _ => return Err(io::Error::other("expected a local drive path")),
            },
            _ => return Err(io::Error::other("expected a local drive path")),
        };
        if !matches!(parts.next(), Some(Component::RootDir)) {
            return Err(io::Error::other("expected an absolute filesystem path"));
        }
        Ok(volume
            .join(char::from(drive).to_string())
            .join(parts.as_path()))
    }
    #[cfg(not(windows))]
    {
        Ok(volume.join(path.strip_prefix("/").map_err(io::Error::other)?))
    }
}

fn path_under_root(root: &Path, path: &Path) -> bool {
    normalized(path).starts_with(root)
}

fn watch_path(watch: &Watch, path: &Path) -> io::Result<()> {
    for entry in path.ancestors() {
        let (Some(parent), Some(child)) = (entry.parent(), entry.file_name()) else {
            break;
        };
        match watch.add(parent, Some(child)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn watch_source(watch: &Watch, source: &Path) -> io::Result<()> {
    watch_path(watch, source)
}

fn collect_tree(watch: &Watch, original: &Path, volume: &Path) -> Result<Tree> {
    coverage(watch_path(watch, original))?;
    coverage(watch.add(original, None))?;
    let target = mirrored(volume, original)?;
    fs::create_dir_all(target.parent().ok_or("missing capture parent")?)?;
    let inventory = Inventory::read(original, Some(&target)).map_err(capture_error)?;
    for directory in inventory.directories() {
        coverage(watch.add(&original.join(directory), None))?;
    }
    Ok(Tree {
        original: original.to_owned(),
        inventory,
    })
}

fn collect_file(watch: &Watch, project: &Path, original: &Path, volume: &Path) -> Result<Exact> {
    let grant = file_grant(project, original)?;
    let path = normalized(original);
    if matches!(grant, Grant::Exact(_)) {
        // Watch a denied link from its parent so replacing it can recover the
        // build. Registering a directory watch through it would report lost
        // coverage indefinitely instead of reporting the denied dependency.
        let ancestors: Vec<_> = path.ancestors().skip(1).collect();
        for ancestor in ancestors.into_iter().rev() {
            if fs::symlink_metadata(ancestor).is_ok_and(|metadata| {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                }
                #[cfg(not(windows))]
                metadata.is_symlink()
            }) {
                coverage(watch_path(watch, ancestor))?;
                return Err("external input has a linked directory component".into());
            }
        }
    }
    coverage(watch_path(watch, &path))?;
    let destination = mirrored(volume, original)?;
    fs::create_dir_all(destination.parent().ok_or("missing capture parent")?)?;
    let observation = grant.read(Some(&destination)).map_err(dependency_error)?;
    Ok(Exact {
        original: original.to_owned(),
        observation,
    })
}

fn file_grant<'a>(project: &'a Path, original: &'a Path) -> Result<Grant<'a>> {
    if path_under_root(project, original) && original.starts_with(project) {
        Ok(Grant::Root {
            root: project,
            relative: original.strip_prefix(project)?,
        })
    } else {
        Ok(Grant::Exact(original))
    }
}

fn is_manifest(project_file: &Path) -> bool {
    matches!(
        project_file.extension().and_then(|item| item.to_str()),
        Some("yaml" | "yml")
    )
}

fn manifest(project_file: &Path, volume: &Path) -> Result<Option<Value>> {
    if is_manifest(project_file) {
        let contents = fs::read(mirrored(volume, project_file)?)?;
        Ok(Some(serde_yaml::from_slice(&contents)?))
    } else {
        Ok(None)
    }
}

fn code_root(config: Option<&Value>, project: &Path) -> Option<PathBuf> {
    config
        .and_then(|config| config["code"]["root"].as_str())
        .map(|code| normalized(&original_join(project, code)))
}

fn path_string(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| "compiler path is not UTF-8".into())
}

impl Snapshot {
    /// Capture the compiler working tree before any execution starts.
    pub fn capture(
        source: &Path,
        runtime: &Path,
        execution: Option<Execution>,
        watch: &Watch,
    ) -> Result<Self> {
        let live = execution == Some(Execution::Run);
        let project = source.parent().ok_or("preview input has no parent")?;
        let directory = tempfile::Builder::new()
            .prefix("revision-")
            .tempdir_in(runtime)?;
        let sealed = directory.path().join("sealed");
        let work = directory.path().join("work");
        let mut trees = Vec::new();
        let mut exact = Vec::new();
        let mut notices = Vec::new();

        coverage(watch_source(watch, source))?;
        let discovered_code = if live && is_manifest(source) {
            let bytes = file_grant(project, source)?.bytes()?;
            let config: Value = serde_yaml::from_slice(&bytes)?;
            code_root(Some(&config), project)
        } else {
            None
        };
        if live {
            let root = discovered_code
                .as_ref()
                .filter(|code| project.starts_with(code))
                .map_or(project, PathBuf::as_path);
            if runtime.starts_with(root) {
                return Err("runtime directory is inside the execution input tree".into());
            }
            trees.push(collect_tree(watch, root, &sealed)?);
            if let Some(code) = &discovered_code
                && !code.starts_with(root)
            {
                if runtime.starts_with(code) {
                    return Err("runtime directory is inside the configured code root".into());
                }
                trees.push(collect_tree(watch, code, &sealed)?);
            }
        } else {
            exact.push(collect_file(watch, project, source, &sealed)?);
        }
        let mut project_manifest = manifest(source, &sealed)?;
        if live && code_root(project_manifest.as_ref(), project) != discovered_code {
            return Err(CaptureChanged.into());
        }
        let working_base = work;
        let mapped_code = discovered_code
            .as_ref()
            .map(|root| mirrored(&working_base, root))
            .transpose()?;
        if live {
            for tree in &trees {
                let staged = mirrored(&sealed, &tree.original)?;
                let target = mirrored(&working_base, &tree.original)?;
                fs::create_dir_all(target.parent().ok_or("missing working parent")?)?;
                Inventory::read(&staged, Some(&target))?;
                for omitted in tree.inventory.omitted() {
                    notices.push(format!(
                        "omitted unsupported input: {}",
                        tree.original.join(omitted).display()
                    ));
                }
            }
        } else {
            let staged_source = mirrored(&working_base, source)?;
            fs::create_dir_all(staged_source.parent().ok_or("missing source parent")?)?;
            fs::copy(mirrored(&sealed, source)?, staged_source)?;
        }

        if let Some(config) = &mut project_manifest {
            if let Some(files) = config.get_mut("files").and_then(Value::as_sequence_mut) {
                for file in files {
                    let declared = file.as_str().ok_or("file must be a path")?;
                    let original = original_join(project, declared);
                    let working = mirrored(&working_base, &original)?;
                    if !working.is_file() {
                        let dest = mirrored(&sealed, &original)?;
                        if !dest.is_file() {
                            exact.push(collect_file(watch, project, &original, &sealed)?);
                        }
                        fs::create_dir_all(working.parent().ok_or("missing source parent")?)?;
                        fs::copy(dest, working)?;
                    } else {
                        let selected = file_grant(project, &original)?
                            .read(None)
                            .map_err(dependency_error)?;
                        let staged = Grant::Root {
                            root: &working_base,
                            relative: working.strip_prefix(&working_base)?,
                        }
                        .read(None)?;
                        if !selected.same_bytes(&staged) {
                            return Err(CaptureChanged.into());
                        }
                    }
                    *file = Value::String(
                        path_string(&mirrored(&working_base, &original)?)?.to_owned(),
                    );
                }
            }
            if let Some(code) = mapped_code {
                config["code"]["root"] = Value::String(path_string(&code)?.to_owned());
            }
            let staged_source = mirrored(&working_base, source)?;
            // Replace the staged manifest, never the source or a staged symlink.
            fs::remove_file(&staged_source)?;
            fs::write(staged_source, serde_yaml::to_string(config)?)?;
        }
        let input = Input::load(mirrored(&working_base, source)?)?;
        let mut snapshot = Self {
            _directory: directory,
            trees,
            exact,
            input,
            notices,
            sealed,
            working: working_base,
            project: project.to_owned(),
            stylesheets: BTreeSet::new(),
            missing: BTreeSet::new(),
            asset_grants: BTreeMap::new(),
            theme_roots: BTreeSet::new(),
        };
        if execution == Some(Execution::Frozen) {
            let cache = project.join(".scriptorium/freeze.json");
            snapshot.optional_file(&cache, watch)?;
        }
        snapshot.stage_inputs(watch, execution)?;
        Ok(snapshot)
    }

    fn stage_inputs(&mut self, watch: &Watch, execution: Option<Execution>) -> Result<()> {
        let base = self.project.clone();
        let theme = self.input.theme.clone();
        if let Some(staged_theme) = self.stage_theme(&base, &theme, watch, &mut BTreeSet::new())? {
            self.input.theme = path_string(&staged_theme)?.to_owned();
        }
        let stylesheet_paths = match self.input.metadata.get("css") {
            Some(Value::Sequence(paths)) => paths.clone(),
            Some(Value::Null) | None => Vec::new(),
            Some(path) => vec![path.clone()],
        };
        let mut staged_sheets = Vec::new();
        for path in stylesheet_paths {
            let path = original_join(&base, path.as_str().ok_or("css must contain paths")?);
            let staged = self.stage_stylesheet(&path, watch)?;
            let token = staged
                .strip_prefix(&self.input.asset_base)
                .unwrap_or(&staged);
            staged_sheets.push(Value::String(path_string(token)?.to_owned()));
        }
        if !staged_sheets.is_empty() {
            self.input
                .metadata
                .insert("css".into(), Value::Sequence(staged_sheets));
        }
        if let Some(glossary) = self.input.metadata.get("glossary").and_then(Value::as_str) {
            let original = original_join(&base, glossary);
            let staged = self.stage_file(&original, watch)?;
            self.input.metadata.insert(
                "glossary".into(),
                Value::String(path_string(&staged)?.to_owned()),
            );
        }
        if execution.is_some()
            && let Some(execute) = self
                .input
                .metadata
                .get_mut("execute")
                .and_then(Value::as_mapping_mut)
        {
            if let Some(cwd) = execute.get_mut("cwd") {
                let original =
                    original_join(&base, cwd.as_str().ok_or("execute.cwd must be a path")?);
                let path = mirrored(&self.working, &original)?;
                if execution == Some(Execution::Frozen) && path_under_root(&base, &original) {
                    fs::create_dir_all(&path)?;
                }
                if !path.is_dir() {
                    return Err("execute.cwd is outside the captured working tree".into());
                }
                *cwd = Value::String(path_string(&path)?.to_owned());
            }
            if execution == Some(Execution::Run)
                && let Some(paths) = execute
                    .get_mut("pythonpath")
                    .and_then(Value::as_sequence_mut)
            {
                for path in paths {
                    let original =
                        original_join(&base, path.as_str().ok_or("expected an import path")?);
                    let staged = mirrored(&self.working, &original)?;
                    if !staged.is_dir() {
                        return Err(
                            "execute.pythonpath is outside the captured working tree".into()
                        );
                    }
                    *path = Value::String(path_string(&staged)?.to_owned());
                }
            }
        }
        let assets = discover_preview_assets(self.input.clone(), &Options::default())?;
        for asset in assets {
            let location = asset
                .origin
                .as_ref()
                .map(|origin| {
                    format!(
                        "{}:{}: ",
                        self.original_path(&self.input.sources[origin.occurrence].path)
                            .display(),
                        origin.first_line
                    )
                })
                .unwrap_or_default();
            if asset.url.starts_with("file:") {
                return Err(format!("{location}unlisted file URL {:?}", asset.url).into());
            }
            let Some(original) = reference_path(&base, &asset.url)? else {
                self.notices.push(format!(
                    "{location}remote or unsupported asset in the Web preview"
                ));
                continue;
            };
            if !path_under_root(&base, &original) && !self.direct_reference(&asset)? {
                return Err(format!(
                    "{location}external resource must be directly referenced in the source: {:?}",
                    asset.url
                )
                .into());
            }
            let staged = self.stage_file(&original, watch).map_err(|error| {
                if error.is::<CoverageFault>() || error.is::<CaptureChanged>() {
                    error
                } else {
                    format!("{location}asset {:?}: {error}", asset.url).into()
                }
            })?;
            let source = asset.origin.as_ref().map_or(&self.input.path, |origin| {
                &self.input.sources[origin.occurrence].path
            });
            let source = self.resource_source(&self.original_path(source));
            let location = asset.origin.as_ref().map_or(source.clone(), |origin| {
                format!("{source}:{}", origin.first_line)
            });
            self.asset_grants.insert(staged, location);
        }
        Ok(())
    }

    fn original_path(&self, staged: &Path) -> PathBuf {
        staged.strip_prefix(&self.working).map_or_else(
            |_| staged.to_owned(),
            |relative| {
                #[cfg(windows)]
                {
                    if let Some(drive) = relative.components().next() {
                        return PathBuf::from(format!(
                            r"\\?\{}:\",
                            drive.as_os_str().to_string_lossy()
                        ))
                        .join(relative.components().skip(1).collect::<PathBuf>());
                    }
                }
                Path::new("/").join(relative)
            },
        )
    }

    fn resource_source(&self, original: &Path) -> String {
        normalized(original)
            .strip_prefix(&self.project)
            .ok()
            .or_else(|| original.file_name().map(Path::new))
            .map_or_else(|| "Document".into(), |path| path.display().to_string())
    }

    pub fn validate_resources(&self) -> Result<()> {
        for (staged, source) in &self.asset_grants {
            let grant = Grant::Root {
                root: &self.working,
                relative: staged.strip_prefix(&self.working)?,
            };
            grant.read(None).map_err(|error| {
                format!(
                    "{source}: required staged resource is unavailable ({})",
                    error.kind()
                )
            })?;
        }
        Ok(())
    }

    fn direct_reference(&self, asset: &scriptorium_core::Asset) -> Result<bool> {
        if let Some(origin) = &asset.origin {
            let source = &self.input.sources[origin.occurrence];
            let contents = fs::read_to_string(&source.path)?;
            let count = origin.last_line.saturating_sub(origin.first_line) + 1;
            return Ok(contents
                .lines()
                .skip(origin.first_line.saturating_sub(1))
                .take(count)
                .any(|line| line.contains(&asset.url)));
        }
        let declared = self.input.metadata.get("assets");
        Ok(declared.is_some_and(|value| {
            value.as_str() == Some(&asset.url)
                || value.as_sequence().is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry.as_str() == Some(&asset.url))
                })
        }))
    }

    fn stage_theme(
        &mut self,
        base: &Path,
        name: &str,
        watch: &Watch,
        loaded: &mut BTreeSet<PathBuf>,
    ) -> Result<Option<PathBuf>> {
        if !name.starts_with(['.', '~']) && !name.contains(['/', '\\']) {
            return Ok(None);
        }
        let root = if let Some(home) = name.strip_prefix("~/") {
            PathBuf::from(std::env::var_os("HOME").ok_or("HOME is unset")?).join(home)
        } else {
            base.join(name)
        };
        let key = normalized(&root);
        if !loaded.insert(key.clone()) {
            return Err(format!("theme inheritance cycle at {}", root.display()).into());
        }
        let config_path = self.stage_file(&root.join("theme.yml"), watch)?;
        let mut config: Value = serde_yaml::from_slice(&fs::read(&config_path)?)?;
        if let Some(parent) = config.get("extends").and_then(Value::as_str)
            && let Some(parent) = self.stage_theme(&root, parent, watch, loaded)?
        {
            config["extends"] = Value::String(path_string(&parent)?.to_owned());
            fs::remove_file(&config_path)?;
            fs::write(&config_path, serde_yaml::to_string(&config)?)?;
        }
        let style = root.join("styles.css");
        coverage(watch_path(watch, &style))?;
        if style.is_file() {
            self.stage_stylesheet(&style, watch)?;
        }
        for kind in ["components", "masters"] {
            let directory = root.join(kind);
            coverage(watch_path(watch, &directory))?;
            if directory.is_dir() {
                let staged = mirrored(&self.working, &directory)?;
                coverage(watch.add(&directory, None))?;
                if !staged.is_dir() {
                    let captured = collect_tree(watch, &directory, &self.sealed)?;
                    let sealed = mirrored(&self.sealed, &directory)?;
                    Inventory::read(&sealed, Some(&staged))?;
                    self.trees.push(captured);
                }
            }
        }
        let staged_root = mirrored(&self.working, &key)?;
        self.theme_roots.insert(staged_root.clone());
        Ok(Some(staged_root))
    }

    fn stage_stylesheet(&mut self, original: &Path, watch: &Watch) -> Result<PathBuf> {
        let staged = self.stage_file(original, watch)?;
        let source = self.resource_source(original);
        self.asset_grants.insert(staged.clone(), source.clone());
        if !self.stylesheets.insert(normalized(original)) {
            return Ok(staged);
        }
        let css = fs::read_to_string(&staged)?;
        let references = RefCell::new(Vec::new());
        frame::clean_css(
            &css,
            &mut |url| {
                references.borrow_mut().push((false, url.to_owned()));
                None
            },
            &mut |url| {
                references.borrow_mut().push((true, url.to_owned()));
                None
            },
        );
        let base = original.parent().ok_or("stylesheet has no parent")?;
        for (is_import, reference) in references.into_inner() {
            if let Some(path) = reference_path(base, &reference)? {
                if is_import {
                    self.stage_stylesheet(&path, watch)?;
                } else {
                    let staged = self.stage_file(&path, watch)?;
                    self.asset_grants.insert(staged, source.clone());
                }
            } else if !reference.starts_with('#') && !reference.starts_with("data:") {
                self.notices.push(format!(
                    "{}: denied stylesheet resource {reference:?}",
                    original.display()
                ));
            }
        }
        Ok(staged)
    }

    pub fn stage_file(&mut self, original: &Path, watch: &Watch) -> Result<PathBuf> {
        let working = mirrored(&self.working, original)?;
        if working.is_file() {
            let observation = file_grant(&self.project, original)?
                .read(None)
                .map_err(dependency_error)?;
            let staged = Grant::Root {
                root: &self.working,
                relative: working.strip_prefix(&self.working)?,
            }
            .read(None)?;
            if !observation.same_bytes(&staged) {
                return Err(CaptureChanged.into());
            }
            return Ok(working);
        }
        let sealed = mirrored(&self.sealed, original)?;
        if !sealed.is_file() {
            self.exact
                .push(collect_file(watch, &self.project, original, &self.sealed)?);
        }
        fs::create_dir_all(working.parent().ok_or("missing working parent")?)?;
        fs::copy(sealed, &working)?;
        Ok(working)
    }

    fn optional_file(&mut self, path: &Path, watch: &Watch) -> Result<bool> {
        coverage(watch_path(watch, &normalized(path)))?;
        match fs::symlink_metadata(path) {
            Ok(_) => {
                self.stage_file(path, watch)?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.missing.insert(path.to_owned());
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn stage_frozen_outputs(&mut self, paths: &[PathBuf], watch: &Watch) -> Result<bool> {
        let mut staged = false;
        for path in paths {
            let relative = path.strip_prefix(&self.working)?;
            let original = Path::new("/").join(relative);
            if !path_under_root(&self.project, &original) {
                return Err("frozen output is outside the captured project".into());
            }
            if !path.exists() {
                staged |= self.optional_file(&original, watch)?;
            }
        }
        Ok(staged)
    }

    pub fn original_base(&self) -> &Path {
        &self.project
    }

    pub fn resource(&self, base: &Path, reference: &str) -> Option<(PathBuf, Option<String>)> {
        if native_absolute(reference) {
            let path = reference_path(&self.project, reference).ok()??;
            let fragment = reference
                .split_once('#')
                .map(|(_, fragment)| fragment.to_owned());
            return Some((mirrored(&self.working, &path).ok()?, fragment));
        }
        let location = Url::from_directory_path(base).ok()?.join(reference).ok()?;
        let path = if reference.starts_with('/') && !reference.starts_with("//") {
            mirrored(
                &self.working,
                &reference_path(&self.project, reference).ok()??,
            )
            .ok()?
        } else {
            let path = location.to_file_path().ok()?;
            #[cfg(windows)]
            let path = verbatim(&path);
            path
        };
        Some((path, location.fragment().map(str::to_owned)))
    }

    pub fn asset_allowed(&self, staged: &Path) -> bool {
        staged.starts_with(&self.input.asset_base)
            || self.asset_grants.contains_key(staged)
            || self.theme_roots.iter().any(|root| staged.starts_with(root))
    }

    pub fn asset_explicit(&self, staged: &Path) -> bool {
        self.asset_grants.contains_key(staged)
            || self.theme_roots.iter().any(|root| staged.starts_with(root))
    }

    pub fn print_root(&self) -> PathBuf {
        self._directory.path().join("print")
    }

    pub fn working(&self) -> &Path {
        &self.working
    }

    pub fn entry_count(&self) -> usize {
        self.trees
            .iter()
            .map(|tree| tree.inventory.len())
            .sum::<usize>()
            + self.exact.len()
            + self.missing.len()
    }

    /// One complete independent comparison with the original inventory.
    pub fn verify(&self, project: &Path) -> Result<bool> {
        self.verify_observing_reads(project, |_| {})
    }

    fn verify_observing_reads(
        &self,
        project: &Path,
        mut after_read: impl FnMut(&Path),
    ) -> Result<bool> {
        for tree in &self.trees {
            match Inventory::read(&tree.original, None) {
                Ok(inventory) if inventory == tree.inventory => {}
                Ok(_) => return Ok(false),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
            after_read(&tree.original);
        }
        for exact in &self.exact {
            match file_grant(project, &exact.original)?.read(None) {
                Ok(observed) if observed == exact.observation => {}
                Ok(_) => return Ok(false),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
            after_read(&exact.original);
        }
        for missing in &self.missing {
            match fs::symlink_metadata(missing) {
                Ok(_) => return Ok(false),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_source_stays_separate_from_changes_to_its_original() {
        let original_dir = tempfile::tempdir().unwrap();
        let original = original_dir.path().canonicalize().unwrap();
        let runtime_dir = tempfile::tempdir().unwrap();
        let runtime = runtime_dir.path().canonicalize().unwrap();
        let source = original.join("book.yaml");
        let chapter = original.join("chapter.md");
        fs::write(&source, "files: [chapter.md]\n").unwrap();
        fs::write(&chapter, "# Original\n").unwrap();
        let watch = Watch::new().unwrap();
        let snapshot = Snapshot::capture(&source, &runtime, None, &watch).unwrap();
        assert!(snapshot.verify(&original).unwrap());
        fs::write(&chapter, "# Modified\n").unwrap();
        assert!(snapshot.input.markdown.contains("# Original"));
        assert!(!snapshot.verify(&original).unwrap());
    }

    #[test]
    fn sequential_validation_cannot_observe_a_silent_edit_after_its_last_read() {
        let original_dir = tempfile::tempdir().unwrap();
        let original = original_dir.path().canonicalize().unwrap();
        let runtime_dir = tempfile::tempdir().unwrap();
        let runtime = runtime_dir.path().canonicalize().unwrap();
        let source = original.join("book.yaml");
        let a = original.join("a.md");
        let b = original.join("b.md");
        fs::write(&source, "files: [a.md, b.md]\n").unwrap();
        fs::write(&a, "# First\n\nOld alpha.\n").unwrap();
        fs::write(&b, "# Second\n\nOld beta.\n").unwrap();
        let watch = Watch::new().unwrap();
        let snapshot = Snapshot::capture(&source, &runtime, None, &watch).unwrap();
        let before = watch.drain().unwrap();
        #[cfg(target_os = "linux")]
        assert!(before.is_empty());
        #[cfg(any(target_os = "macos", windows))]
        {
            // FSEvents can batch fixture activity. ReadDirectoryChangesW also
            // covers ancestor entries such as the shared temporary directory.
            // Verify every captured input and reject any lost coverage before
            // testing the edit that happens after the last read.
            use super::super::watch::Observation;
            assert!(before.iter().all(|event| *event == Observation::Change));
            assert!(snapshot.verify(&original).unwrap());
        }

        let mut observed = Vec::new();
        assert!(
            snapshot
                .verify_observing_reads(&original, |path| {
                    observed.push(path.to_owned());
                    if path == a {
                        fs::write(&a, "# First\n\nNew alpha.\n").unwrap();
                    }
                })
                .unwrap()
        );
        assert_eq!(observed, [source, a, b]);
        assert!(snapshot.input.markdown.contains("Old alpha."));
        // Delivery before the commit would invalidate this comparison even
        // though the file reads themselves were unchanged.
        #[cfg(target_os = "linux")]
        assert!(!watch.drain().unwrap().is_empty());
        #[cfg(any(target_os = "macos", windows))]
        super::super::native_tests::observed(&watch, |event| {
            *event == super::super::watch::Observation::Change
        });
        assert!(!snapshot.verify(&original).unwrap());
    }

    #[test]
    fn denied_remote_assets_report_the_original_source_line() {
        let project_dir = tempfile::tempdir().unwrap();
        let project = project_dir.path().canonicalize().unwrap();
        let runtime_dir = tempfile::tempdir().unwrap();
        let runtime = runtime_dir.path().canonicalize().unwrap();
        let source = project.join("note.md");
        fs::write(
            &source,
            "# Example\n\n![Remote](http://127.0.0.1:9/hidden.png)\n",
        )
        .unwrap();
        let snapshot = Snapshot::capture(&source, &runtime, None, &Watch::new().unwrap()).unwrap();
        assert_eq!(
            snapshot.notices,
            [format!(
                "{}:3: remote or unsupported asset in the Web preview",
                source.display()
            )],
        );
    }

    #[cfg(unix)]
    #[test]
    fn distinguishes_retryable_input_reads_from_stable_asset_denials() {
        for code in [libc::EIO, libc::EACCES, libc::ENOSPC] {
            assert!(dependency_error(io::Error::from_raw_os_error(code)).is::<CoverageFault>());
        }
        for code in [libc::ENOENT, libc::ELOOP, libc::EXDEV] {
            assert!(dependency_error(io::Error::from_raw_os_error(code)).is::<io::Error>());
        }
    }
}
