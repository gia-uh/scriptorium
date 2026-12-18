//! Collect checkpoint snapshots and validate all destinations before publishing.
use crate::{
    Input, Origin, Result,
    scan::{self, Code, Kind},
};
use regex::Regex;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::{
        LazyLock,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy)]
pub enum Selection<'a> {
    Final,
    List,
    One(&'a str),
    All,
}

pub enum Outcome {
    Labels(Vec<String>),
    Files(Vec<PathBuf>),
    Drift(Vec<PathBuf>),
}

struct Marker {
    label: String,
    end: usize,
    origin: Origin,
    description: String,
}

#[derive(Default)]
struct Chapter {
    blocks: Vec<TangleBlock>,
    markers: Vec<Marker>,
}

struct TangleBlock {
    code: Code,
    body_at: usize,
}

struct Fragment<'a> {
    text: String,
    parts: Vec<(usize, &'a TangleBlock)>,
}

static OPEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(`{3,}|~{3,})\s*(.*?)\s*$").unwrap());
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^checkpoint[ \t]+([a-z0-9][a-z0-9_-]*)$").unwrap());
static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^([ \t]*)<<([\w.-]+)>>[ \t]*$").unwrap());

fn location(input: &Input, origin: &Origin) -> String {
    format!(
        "{}:{}",
        input.sources[origin.occurrence].path.display(),
        origin.first_line
    )
}

/// A named program boundary in the original source.
#[derive(Debug)]
pub struct Checkpoint {
    pub label: String,
    pub description: String,
    pub origin: Origin,
}

/// Validate checkpoint structures and return their metadata in source order.
pub fn checkpoints(input: &Input) -> Result<Vec<Checkpoint>> {
    Ok(chapters(input)?
        .into_iter()
        .flat_map(|chapter| chapter.markers)
        .map(|marker| Checkpoint {
            label: marker.label,
            description: marker.description,
            origin: marker.origin,
        })
        .collect())
}

fn inline_description(description: &str) -> bool {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    if description.trim().is_empty() {
        return true;
    }
    // CommonMark can treat component lines as part of a paragraph.
    let (nested_marker, literals) = scan::checkpoint_context(description);
    if nested_marker.is_some()
        || scan::scan_with_literals(description, &literals)
            .iter()
            .any(|node| !matches!(node.kind, Kind::Markdown(_)))
    {
        return false;
    }
    let mut events = Parser::new(description);
    if !matches!(events.next(), Some(Event::Start(Tag::Paragraph))) {
        return false;
    }
    for event in events.by_ref() {
        if matches!(event, Event::End(TagEnd::Paragraph)) {
            return events.next().is_none();
        }
    }
    false
}

fn scan_chapter(
    input: &Input,
    text: &str,
    base: usize,
    stem: &str,
    nested: bool,
    out: &mut Chapter,
) -> Result<()> {
    let (nested_marker, literals) = scan::checkpoint_context(text);
    if let Some(at) = nested_marker {
        let start = base + at;
        let origin = input.origin(start..start + 1).unwrap();
        return Err(format!(
            "{}: malformed or nested checkpoint",
            location(input, &origin)
        )
        .into());
    }
    for node in scan::scan_with_literals(text, &literals) {
        let start = base + node.range.start;
        match node.kind {
            Kind::Markdown(md) => {
                let mut lines = md.split_inclusive('\n').peekable();
                let mut offset = start;
                let mut comment = false;
                let mut raw = None;
                while let Some(line) = lines.next() {
                    let at = offset;
                    offset += line.len();
                    if comment || scan::opens_comment(line) {
                        comment = if comment { !line.contains("-->") } else { true };
                        continue;
                    }
                    if let Some(name) = raw {
                        if crate::html::raw_text_closes(line, name) {
                            raw = None;
                        }
                        continue;
                    }
                    if let Some(name) = crate::html::raw_text_open(line) {
                        if !crate::html::raw_text_closes(line, name) {
                            raw = Some(name);
                        }
                        continue;
                    }
                    let Some(open) = OPEN.captures(line.trim_end_matches('\n')) else {
                        continue;
                    };
                    let fence = &open[1];
                    let mut body = String::new();
                    let mut closed = false;
                    for line in lines.by_ref() {
                        offset += line.len();
                        let trimmed = line.trim_end();
                        if trimmed.len() >= fence.len()
                            && trimmed.bytes().all(|b| b == fence.as_bytes()[0])
                        {
                            closed = true;
                            break;
                        }
                        body.push_str(line);
                    }
                    if (closed || offset < text.len() + base) && body.ends_with('\n') {
                        body.pop();
                    }
                    out.blocks.push(TangleBlock {
                        code: Code::parse(&open[2], body, input.origin(at..offset), stem),
                        body_at: at + line.len(),
                    });
                }
            }
            Kind::Component(info, body, body_at)
                if info.split_whitespace().next() == Some("checkpoint") =>
            {
                let origin = input.origin(start..start + 1).unwrap();
                let loc = location(input, &origin);
                let label = LABEL.captures(info).map(|c| c[1].to_owned());
                let close = &text[body_at + body.len()..node.range.end];
                if nested
                    || label.is_none()
                    || close.trim_end_matches('\n').trim_end() != ":::"
                    || !text[node.range.start..].starts_with("::: ")
                    || !inline_description(body)
                {
                    return Err(format!("{loc}: malformed or nested checkpoint").into());
                }
                let label = label.unwrap();
                if let Some(first) = out.markers.iter().find(|m| m.label == label) {
                    return Err(format!(
                        "{loc}: duplicate checkpoint '{label}' (first at {})",
                        location(input, &first.origin)
                    )
                    .into());
                }
                out.markers.push(Marker {
                    label,
                    end: out.blocks.len(),
                    origin,
                    description: body.trim().into(),
                });
            }
            Kind::Component(_, body, body_at) => {
                scan_chapter(input, body, base + body_at, stem, true, out)?
            }
            Kind::Break => {}
        }
    }
    Ok(())
}

fn chapters(input: &Input) -> Result<Vec<Chapter>> {
    input
        .sources
        .iter()
        .map(|source| {
            let mut chapter = Chapter::default();
            scan_chapter(
                input,
                &input.markdown[source.assembled.clone()],
                source.assembled.start,
                source
                    .path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or("invalid source stem")?,
                false,
                &mut chapter,
            )?;
            Ok(chapter)
        })
        .collect()
}

fn expand(
    body: &str,
    parts: &[(usize, &TangleBlock)],
    fragments: &HashMap<&str, Fragment<'_>>,
    chain: &mut Vec<String>,
    input: &Input,
) -> Result<String> {
    let mut expanded = String::new();
    let mut offset = 0;
    for m in REFERENCE.captures_iter(body) {
        let full = m.get(0).unwrap();
        let name = &m[2];
        let source = || {
            let (start, block) = parts
                .iter()
                .rev()
                .find(|(start, _)| *start <= full.start())
                .unwrap();
            let at = block.body_at + full.start() - start;
            let origin = input
                .origin(at..at + 1)
                .or_else(|| block.code.origin.clone())
                .unwrap();
            location(input, &origin)
        };
        if chain.iter().skip(1).any(|entry| entry == name) {
            return Err(format!(
                "recursive fragment '{name}': {} → {name} ({})",
                chain.join(" → "),
                source()
            )
            .into());
        }
        let fragment = fragments.get(name).ok_or_else(|| {
            format!(
                "undefined fragment '{name}': {} → {name} ({})",
                chain.join(" → "),
                source()
            )
        })?;
        chain.push(name.to_owned());
        let replacement = expand(&fragment.text, &fragment.parts, fragments, chain, input)?;
        chain.pop();
        expanded.push_str(&body[offset..full.start()]);
        for line in replacement
            .strip_suffix('\n')
            .unwrap_or(&replacement)
            .split_inclusive('\n')
        {
            if !line.trim().is_empty() {
                expanded.push_str(&m[1]);
            }
            expanded.push_str(line);
        }
        offset = full.end();
    }
    expanded.push_str(&body[offset..]);
    Ok(expanded)
}

struct Export {
    path: String,
    content: String,
    context: String,
}

fn definitions<'a>(
    input: &Input,
    blocks: impl IntoIterator<Item = &'a TangleBlock>,
    label: &str,
) -> Result<HashMap<&'a str, Fragment<'a>>> {
    let mut fragments = HashMap::<&str, Fragment>::new();
    for block in blocks {
        let code = &block.code;
        let origin = code.origin.as_ref().unwrap();
        if let Some(name) = &code.append {
            if code.fragment.is_some() || code.export.is_some() || code.run || code.continuation {
                return Err(format!(
                    "{} [{label}]: append '{name}' conflicts with another directive",
                    location(input, origin)
                )
                .into());
            }
            let fragment = fragments.get_mut(name.as_str()).ok_or_else(|| {
                format!(
                    "{} [{label}]: append before definition '{name}'",
                    location(input, origin)
                )
            })?;
            if !code.source.is_empty() {
                if !fragment.text.is_empty() && !fragment.text.ends_with('\n') {
                    fragment.text.push('\n');
                }
                fragment.parts.push((fragment.text.len(), block));
                fragment.text.push_str(&code.source);
            }
        } else if let Some(name) = &code.fragment {
            fragments.insert(
                name.as_str(),
                Fragment {
                    text: code.source.clone(),
                    parts: vec![(0, block)],
                },
            );
        }
    }
    Ok(fragments)
}

fn collect<'a>(
    input: &Input,
    blocks: impl IntoIterator<Item = &'a TangleBlock>,
    label: &str,
) -> Result<Vec<Export>> {
    let mut exports = Vec::<Export>::new();
    let blocks: Vec<_> = blocks.into_iter().collect();
    let fragments = definitions(input, blocks.iter().copied(), label)?;
    for block in blocks {
        let code = &block.code;
        if let Some(path) = &code.export {
            let context = format!(
                "{} [{label}] {path}",
                location(input, code.origin.as_ref().unwrap())
            );
            let content = expand(
                &code.source,
                &[(0, block)],
                &fragments,
                &mut vec![path.clone()],
                input,
            )
            .map_err(|error| format!("{context}: {error}"))?;
            if let Some(export) = exports.iter_mut().find(|export| export.path == *path) {
                export.content.push('\n');
                export.content.push_str(&content);
            } else {
                exports.push(Export {
                    path: path.clone(),
                    content,
                    context,
                });
            }
        }
    }
    for export in &mut exports {
        export
            .content
            .truncate(export.content.trim_end_matches('\n').len());
        export.content.push('\n');
    }
    Ok(exports)
}

pub(crate) fn directory(path: &Path) -> Result<PathBuf> {
    if path.components().next_back() == Some(Component::ParentDir) {
        let parent = directory(path.parent().ok_or("invalid root")?)?;
        return Ok(parent.parent().unwrap_or(&parent).to_owned());
    }
    match fs::canonicalize(path) {
        Ok(path) if path.is_dir() => Ok(path),
        Ok(path) => Err(format!("{}: expected a directory", path.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !path.is_symlink() => {
            let parent = path.parent().ok_or(error)?;
            Ok(directory(parent)?.join(path.file_name().ok_or("invalid root")?))
        }
        Err(error) => Err(format!("{}: {error}", path.display()).into()),
    }
}

fn target(root: &Path, relative: &Path, context: &str) -> Result<PathBuf> {
    let name = relative
        .file_name()
        .ok_or_else(|| format!("{context}: expected a relative file path"))?;
    if relative.is_absolute() {
        return Err(format!("{context}: unsafe path {}", relative.display()).into());
    }
    let mut directory_prefix = root.to_path_buf();
    for component in relative.parent().unwrap_or(Path::new("")).components() {
        match component {
            Component::Normal(name) => {
                directory_prefix.push(name);
                directory_prefix =
                    directory(&directory_prefix).map_err(|error| format!("{context}: {error}"))?;
                if !directory_prefix.starts_with(root) {
                    return Err(format!("{context}: directory escapes snapshot root").into());
                }
            }
            Component::ParentDir if directory_prefix != root => {
                directory_prefix.pop();
            }
            Component::CurDir => {}
            _ => return Err(format!("{context}: unsafe path {}", relative.display()).into()),
        }
    }
    let path = directory_prefix.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            Err(format!("{context}: destination is not a regular file").into())
        }
        Ok(_) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path),
        Err(error) => Err(format!("{context}: {error}").into()),
    }
}

struct WritePlan {
    bytes: String,
    context: String,
    automatic: bool,
    snapshot: PathBuf,
}

fn destination_key(path: &Path, context: &str) -> Result<PathBuf> {
    let mut parent = PathBuf::new();
    let mut key = PathBuf::new();
    let mut folds = false;
    for component in path.components() {
        if let Component::Normal(name) = component {
            if let Some(value) = directory_casefold(&parent) {
                folds = value;
            }
            if folds {
                let name = name
                    .to_str()
                    .filter(|name| name.is_ascii())
                    .ok_or_else(|| {
                        format!(
                            "{context}: cannot establish Unicode destination identity for {}",
                            path.display()
                        )
                    })?;
                key.push(name.to_ascii_lowercase());
            } else {
                key.push(name);
            }
        } else {
            key.push(component.as_os_str());
        }
        parent.push(component.as_os_str());
    }
    Ok(key)
}

#[cfg(target_os = "linux")]
fn directory_casefold(path: &Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    let file = fs::File::open(path).ok()?;
    // FS_IOC_GETFLAGS reads the ext4/f2fs per-directory casefold flag.
    let mut flags: libc::c_long = 0;
    let request = 0x8000_6601 | (std::mem::size_of::<libc::c_long>() as libc::c_ulong) << 16;
    let status = unsafe { libc::ioctl(file.as_raw_fd(), request as _, &mut flags) };
    if status == 0 {
        return Some(flags & 0x4000_0000 != 0);
    }
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    let status = unsafe { libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) };
    if status == 0 {
        let kind = unsafe { info.assume_init() }.f_type;
        // tmpfs and XFS use byte-sensitive names without this ioctl.
        if matches!(kind, 0x0102_1994 | 0x5846_5342) {
            return Some(false);
        }
    }
    Some(true)
}

#[cfg(target_vendor = "apple")]
fn directory_casefold(path: &Path) -> Option<bool> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    match unsafe { libc::pathconf(path.as_ptr(), libc::_PC_CASE_SENSITIVE) } {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
fn directory_casefold(path: &Path) -> Option<bool> {
    path.exists().then_some(true)
}

fn insert(plan: &mut BTreeMap<PathBuf, WritePlan>, path: PathBuf, entry: WritePlan) -> Result<()> {
    let key = destination_key(&path, &entry.context)?;
    for (other, prior) in plan.iter() {
        let other_key = destination_key(other, &prior.context)?;
        if path == *other
            && entry.snapshot == prior.snapshot
            && (entry.automatic || prior.automatic)
        {
            if !entry.automatic {
                plan.insert(path, entry);
            }
            return Ok(());
        }
        if key.starts_with(&other_key) || other_key.starts_with(&key) {
            return Err(format!(
                "{} and {}: conflicting destinations {} and {}",
                prior.context,
                entry.context,
                other.display(),
                path.display()
            )
            .into());
        }
    }
    plan.insert(path, entry);
    Ok(())
}

fn add_snapshot(
    plan: &mut BTreeMap<PathBuf, WritePlan>,
    root: &Path,
    prefix: &Path,
    exports: Vec<Export>,
) -> Result<()> {
    let requested = root.join(prefix);
    let snapshot = directory(&requested)?;
    if !snapshot.starts_with(root) || snapshot != requested {
        return Err(format!(
            "{}: snapshot root aliases another destination",
            requested.display()
        )
        .into());
    }
    for export in exports {
        let path = target(&snapshot, Path::new(&export.path), &export.context)?;
        if path.extension().is_some_and(|ext| ext == "py") {
            for parent in path
                .ancestors()
                .skip(1)
                .take_while(|parent| *parent != snapshot)
            {
                let rel = parent.join("__init__.py");
                let init = target(&snapshot, rel.strip_prefix(&snapshot)?, &export.context)?;
                {
                    insert(
                        plan,
                        init,
                        WritePlan {
                            bytes: String::new(),
                            context: export.context.clone(),
                            automatic: true,
                            snapshot: snapshot.clone(),
                        },
                    )?;
                }
            }
        }
        insert(
            plan,
            path,
            WritePlan {
                bytes: export.content,
                context: export.context,
                automatic: false,
                snapshot: snapshot.clone(),
            },
        )?;
    }
    Ok(())
}

static TEMP: AtomicU64 = AtomicU64::new(0);

fn replace(path: &Path, entry: &WritePlan) -> io::Result<()> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let (temporary, mut file) = loop {
        let id = TEMP.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".scriptorium-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = file.write_all(entry.bytes.as_bytes());
    drop(file);
    let result = written.and_then(|()| {
        if entry.automatic {
            fs::hard_link(&temporary, path).or_else(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(error)
                }
            })
        } else {
            fs::rename(&temporary, path)
        }
    });
    let _ = fs::remove_file(temporary);
    result
}

/// Plan one or more requested roots together. Listing is valid for one request.
pub fn extract(
    input: &Input,
    project: bool,
    requests: &[(Selection<'_>, PathBuf)],
    test: bool,
) -> Result<Outcome> {
    let chapters = chapters(input)?;
    let mut plan = BTreeMap::new();
    for (mode, root) in requests {
        let mut stems = HashMap::new();
        let mut labels = Vec::new();
        let mut contributing = Vec::new();
        if !matches!(mode, Selection::Final) {
            for (index, chapter) in chapters.iter().enumerate() {
                let source = &input.sources[index];
                let stem = source.path.file_stem().and_then(|v| v.to_str()).unwrap();
                if project
                    && chapter.markers.is_empty()
                    && chapter.blocks.iter().all(|block| {
                        let code = &block.code;
                        code.export.is_none() && code.fragment.is_none() && code.append.is_none()
                    })
                {
                    continue;
                }
                if project {
                    if let Some(previous) = stems.insert(stem, index) {
                        return Err(format!(
                            "duplicate contributing stem '{stem}': files[{}] {} and files[{}] {}",
                            previous + 1,
                            input.sources[previous].path.display(),
                            index + 1,
                            source.path.display()
                        )
                        .into());
                    }
                }
                contributing.push((stem, chapter));
                labels.extend(chapter.markers.iter().map(|m| {
                    if project {
                        format!("{stem}/{}", m.label)
                    } else {
                        m.label.clone()
                    }
                }));
            }
        }
        if matches!(mode, Selection::List) {
            return Ok(Outcome::Labels(labels));
        }
        let root = directory(&std::env::current_dir()?.join(root))?;
        let mut selected = false;
        match mode {
            Selection::Final => {
                let exports = collect(input, chapters.iter().flat_map(|ch| &ch.blocks), "final")?;
                if !exports.is_empty() {
                    add_snapshot(&mut plan, &root, Path::new(""), exports)?;
                    selected = true;
                }
            }
            Selection::One(wanted) if !labels.iter().any(|label| label == wanted) => {
                return Err(format!(
                    "{}: unknown checkpoint '{wanted}'; valid choices: {}",
                    input.path.display(),
                    labels.join(", ")
                )
                .into());
            }
            Selection::One(_) | Selection::All => {
                for (stem, chapter) in contributing {
                    let prefix = if project {
                        Path::new(stem)
                    } else {
                        Path::new("")
                    };
                    for marker in &chapter.markers {
                        let label = if project {
                            format!("{stem}/{}", marker.label)
                        } else {
                            marker.label.clone()
                        };
                        let directory = match mode {
                            Selection::One(wanted) if *wanted == label => PathBuf::new(),
                            Selection::All => prefix.join(&marker.label),
                            _ => continue,
                        };
                        let exports = collect(input, &chapter.blocks[..marker.end], &label)?;
                        if exports.is_empty() {
                            return Err(format!(
                                "{} [{label}]: no exports",
                                location(input, &marker.origin)
                            )
                            .into());
                        }
                        add_snapshot(&mut plan, &root, &directory, exports)?;
                        selected = true;
                    }
                    if matches!(mode, Selection::All) {
                        let exports = collect(input, &chapter.blocks, "final")?;
                        if !exports.is_empty() {
                            add_snapshot(&mut plan, &root, prefix, exports)?;
                            selected = true;
                        }
                    }
                }
            }
            Selection::List => unreachable!(),
        }
        if !selected {
            let path = input
                .sources
                .first()
                .map_or(input.asset_base.as_path(), |source| source.path.as_path());
            return Err(format!("{}: no exports in selected snapshot", path.display()).into());
        }
    }
    let output_root = requests
        .first()
        .map(|(_, root)| directory(&std::env::current_dir()?.join(root)))
        .transpose()?;
    let mut paths = Vec::new();
    for (path, entry) in plan {
        if test {
            // Package initializers created implicitly are outside the authored exports.
            if entry.automatic || fs::read(&path).is_ok_and(|bytes| bytes == entry.bytes.as_bytes())
            {
                continue;
            }
        } else {
            if entry.automatic && path.exists() {
                continue;
            }
            replace(&path, &entry).map_err(|error| {
                format!(
                    "{}: {}: {error}; completed: {paths:?}",
                    entry.context,
                    path.display()
                )
            })?;
        }
        paths.push(
            path.strip_prefix(output_root.as_ref().unwrap())
                .unwrap_or(&path)
                .to_owned(),
        );
    }
    Ok(if test && !paths.is_empty() {
        Outcome::Drift(paths)
    } else {
        Outcome::Files(paths)
    })
}

/// Prepare importable exports without creating an artifact for an empty source.
pub(crate) fn execution_exports(input: &Input, cwd: &Path) -> Result<()> {
    let chapters = chapters(input)?;
    let exports = collect(input, chapters.iter().flat_map(|ch| &ch.blocks), "final")?;
    if exports.is_empty() {
        return Ok(());
    }
    let mut plan = BTreeMap::new();
    let root = directory(cwd)?;
    add_snapshot(&mut plan, &root, Path::new(""), exports)?;
    let mut completed = Vec::new();
    for (path, entry) in plan {
        if entry.automatic && path.exists() {
            continue;
        }
        replace(&path, &entry).map_err(|error| {
            format!(
                "{}: {}: {error}; completed: {completed:?}",
                entry.context,
                path.display()
            )
        })?;
        completed.push(path);
    }
    Ok(())
}
