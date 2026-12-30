//! Execute cells in fresh subprocesses and read the legacy freeze cache.
use crate::{Code, Input, Origin, Result, escape, scalar};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const DRIVER: &str = include_str!("cell_driver.py");
const MARK: &str = "\0SCRIPTORIUM_CELL\0";
const BUNDLE: &str = "\0SCRIPTORIUM_BUNDLE\0";
static LEGACY_BLANK_LINES: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\n{3,}").unwrap());

fn legacy_source(source: &str) -> String {
    let wrapped = format!("\n{source}\n");
    let collapsed = LEGACY_BLANK_LINES.replace_all(&wrapped, "\n\n");
    collapsed
        .strip_prefix('\n')
        .and_then(|text| text.strip_suffix('\n'))
        .unwrap_or(collapsed.as_ref())
        .to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Execution {
    Run,
    Frozen,
}

/// Cell results from one compilation, owned by the caller's revision.
#[derive(Default)]
pub struct RecordedExecution {
    cells: Vec<RecordedCell>,
    frozen_assets: Vec<PathBuf>,
    elapsed: Duration,
    interpreters: HashMap<String, InterpreterInput>,
}

impl RecordedExecution {
    /// Time spent evaluating or replaying the recorded cells.
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// Interpreter commands, executable identities, and import paths used
    /// by live cells in this revision.
    pub fn interpreters(&self) -> impl Iterator<Item = &InterpreterInput> {
        self.interpreters.values()
    }

    /// Generated files referred to by a frozen replay which were unavailable
    /// in the working tree when it ran.
    pub fn missing_frozen_assets(&self) -> &[PathBuf] {
        &self.frozen_assets
    }
}

#[derive(Clone, Debug)]
pub struct InterpreterInput {
    pub command: Vec<String>,
    pub import_paths: Vec<PathBuf>,
    pub lookup: PathBuf,
    pub executable: PathBuf,
    pub digest: [u8; 32],
}

impl InterpreterInput {
    pub fn matches(&self) -> io::Result<bool> {
        match self.lookup.canonicalize() {
            Ok(executable) if executable == self.executable => {
                Ok(executable_digest(&executable)? == self.digest)
            }
            Ok(_) => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

fn executable_digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    io::copy(&mut file, &mut digest)?;
    Ok(digest.finalize().into())
}

#[cfg(not(windows))]
fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}

struct RecordedCell {
    code: Code,
    output: String,
    warnings: Vec<String>,
}

pub(crate) enum Evaluation<'a> {
    Disabled,
    Execute(Box<Session>, Option<&'a mut RecordedExecution>),
    Replay(&'a RecordedExecution, usize),
}

impl Evaluation<'_> {
    pub(crate) fn reset(&mut self) {
        if let Self::Execute(session, _) = self {
            session.reset();
        }
    }

    pub(crate) fn run(
        &mut self,
        code: &Code,
        input: &Input,
        warnings: &mut Vec<String>,
    ) -> Result<String> {
        match self {
            Self::Disabled => Ok(String::new()),
            Self::Execute(session, recording) => {
                if let Some(recording) = recording
                    && session.mode == Execution::Run
                    && !recording.interpreters.contains_key(&code.language)
                    && let Some(input) = session.interpreter(&code.language)?
                {
                    recording.interpreters.insert(code.language.clone(), input);
                }
                let first = warnings.len();
                let started = Instant::now();
                let output = session.run(code, input, warnings)?;
                if let Some(recording) = recording {
                    recording.elapsed += started.elapsed();
                    recording.cells.push(RecordedCell {
                        code: code.clone(),
                        output: output.clone(),
                        warnings: warnings[first..].to_vec(),
                    });
                }
                Ok(output)
            }
            Self::Replay(recording, next) => {
                let cell = recording
                    .cells
                    .get(*next)
                    .filter(|cell| &cell.code == code)
                    .ok_or("print edition code differs from the recorded compilation")?;
                *next += 1;
                warnings.extend_from_slice(&cell.warnings);
                Ok(cell.output.clone())
            }
        }
    }

    pub(crate) fn evidence(&mut self) -> Vec<Json> {
        match self {
            Self::Execute(session, _) => std::mem::take(&mut session.evidence),
            _ => Vec::new(),
        }
    }

    pub(crate) fn omitted(&self) -> bool {
        matches!(self, Self::Execute(session, _) if session.evidence.last().is_some_and(|cell| cell["status"]=="source_only"))
    }

    pub(crate) fn finish(&mut self) -> Result<()> {
        if let Self::Execute(session, Some(recording)) = self {
            recording.frozen_assets = session.missing_frozen_assets.take();
        }
        if let Self::Replay(recording, count) = self
            && *count != recording.cells.len()
        {
            return Err("print edition omitted recorded code cells".into());
        }
        Ok(())
    }
}

fn verify_files(base: &Path, files: &Json) -> bool {
    let Some(files) = files.as_object() else {
        return false;
    };
    files.iter().all(|(name, expected)| {
        let path = Path::new(name);
        if !path
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return false;
        }
        let Ok(file) = base.join(path).canonicalize() else {
            return false;
        };
        file.starts_with(base)
            && file.is_file()
            && executable_digest(&file).is_ok_and(|hash| {
                expected
                    == &json!(
                        hash.iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>()
                    )
            })
    })
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut repr = String::new();
    repr.push(quote);
    for c in text.chars() {
        match c {
            '\\' => repr.push_str("\\\\"),
            '\n' => repr.push_str("\\n"),
            '\r' => repr.push_str("\\r"),
            '\t' => repr.push_str("\\t"),
            c if c == quote => {
                repr.push('\\');
                repr.push(c);
            }
            c if c != ' '
                && (c.is_control()
                    || c.is_whitespace()
                    || NONPRINTABLE.is_match(c.encode_utf8(&mut [0; 4]))) =>
            {
                let cp = c as u32;
                if cp <= 0xff {
                    repr.push_str(&format!("\\x{cp:02x}"));
                } else if cp <= 0xffff {
                    repr.push_str(&format!("\\u{cp:04x}"));
                } else {
                    repr.push_str(&format!("\\U{cp:08x}"));
                }
            }
            c => repr.push(c),
        }
    }
    repr.push(quote);
    repr
}

static NONPRINTABLE: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{C}\p{Z}]").unwrap());

fn list_repr(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|value| repr(value))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

struct CellResult {
    stdout: String,
    stderr: String,
    failed: bool,
}

impl CellResult {
    fn cached(value: &Json) -> Option<Self> {
        if let Some(text) = value.as_str() {
            return Some(Self {
                stdout: text.into(),
                stderr: String::new(),
                failed: false,
            });
        }
        let fields = value.as_object()?;
        if !fields.keys().all(|key| {
            matches!(
                key.as_str(),
                "stdout" | "stderr" | "failed" | "dependencies"
            )
        }) {
            return None;
        }
        Some(Self {
            stdout: fields.get("stdout")?.as_str()?.into(),
            stderr: match fields.get("stderr") {
                Some(v) => v.as_str()?.into(),
                None => String::new(),
            },
            failed: match fields.get("failed") {
                Some(v) => v.as_bool()?,
                None => false,
            },
        })
    }
}

pub(crate) struct Session {
    evidence: Vec<Json>,
    cwd: PathBuf,
    base: PathBuf,
    timeout: Duration,
    cmd: HashMap<String, Vec<String>>,
    search: Vec<PathBuf>,
    execution_search: Vec<PathBuf>,
    bytecode_prefix: Option<PathBuf>,
    chain: HashMap<String, Vec<String>>,
    cache: serde_json::Map<String, Json>,
    cache_path: PathBuf,
    mode: Execution,
    salts: Option<Vec<String>>,
    interval: usize,
    missing_frozen_assets: RefCell<Vec<PathBuf>>,
    cancelled: Option<Arc<AtomicBool>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(prefix) = &self.bytecode_prefix {
            let _ = fs::remove_dir(prefix);
        }
    }
}

impl Session {
    pub(crate) fn new(input: &Input, mode: Execution) -> Result<Self> {
        Self::with_legacy_base(input, mode, None, None)
    }

    pub(crate) fn with_legacy_base(
        input: &Input,
        mode: Execution,
        original_base: Option<&Path>,
        cancelled: Option<Arc<AtomicBool>>,
    ) -> Result<Self> {
        let settings = input
            .metadata
            .get("execute")
            .and_then(|value| value.as_mapping());
        let get = |key| settings.and_then(|settings| settings.get(key));
        let base = input.asset_base.clone();
        let cwd = get("cwd").map_or_else(
            || Ok(base.clone()),
            |v| {
                v.as_str()
                    .map(|p| base.join(p))
                    .ok_or("execute.cwd must be a path")
            },
        )?;
        let timeout = match get("timeout") {
            Some(value) => scalar(value).parse::<f64>()?,
            None => 30.0,
        };
        let timeout =
            Duration::try_from_secs_f64(timeout).map_err(|_| "invalid execute.timeout")?;
        let mut cmd = HashMap::new();
        for (lang, bin, flag) in [
            ("python", "python3", "-"),
            ("py", "python3", "-"),
            ("bash", "bash", "-s"),
            ("sh", "sh", "-s"),
            ("js", "node", "-"),
            ("node", "node", "-"),
        ] {
            cmd.insert(lang.into(), vec![bin.into(), flag.into()]);
        }
        if let Some(interpreters) = get("interpreters") {
            for (lang, tokens) in interpreters
                .as_mapping()
                .ok_or("execute.interpreters must be a mapping")?
            {
                let tokens = tokens
                    .as_sequence()
                    .ok_or("interpreter command must be a sequence")?;
                let tokens: Vec<String> = tokens
                    .iter()
                    .map(|token| {
                        token
                            .as_str()
                            .map(str::to_owned)
                            .ok_or("interpreter token must be a string")
                    })
                    .collect::<std::result::Result<_, _>>()?;
                if tokens.first().is_none_or(String::is_empty) {
                    return Err("interpreter command is empty".into());
                }
                cmd.insert(
                    lang.as_str()
                        .ok_or("interpreter language must be a string")?
                        .into(),
                    tokens,
                );
            }
        }
        let key_base = if mode == Execution::Frozen {
            original_base.unwrap_or(&base)
        } else {
            &base
        };
        let mut search = Vec::new();
        if let Some(root) = &input.code_root {
            search.push(crate::tangle::directory(&key_base.join(root))?);
        }
        if let Some(paths) = get("pythonpath") {
            for path in paths
                .as_sequence()
                .ok_or("execute.pythonpath must be a sequence")?
            {
                search.push(crate::tangle::directory(
                    &key_base.join(path.as_str().ok_or("expected an import path")?),
                )?);
            }
        }
        let salts = match get("freeze").map(scalar).as_deref() {
            None | Some("block") => None,
            Some("file") => Some(crate::salt::file_salts(&input.markdown)),
            Some(value) => {
                return Err(
                    format!("invalid execute.freeze '{value}', expected block or file").into(),
                );
            }
        };
        let cache_path = base.join(".scriptorium/freeze.json");
        let cache = fs::read(&cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut execution_search = search.clone();
        if mode == Execution::Run {
            let named_examples = input
                .outputs
                .values()
                .any(|output| output["format"].as_str() == Some("tangle"));
            if named_examples {
                let export_root = execution_directory(&base)?;
                crate::tangle::execution_exports(input, &export_root)?;
                if let Some(root) = input.code_root.as_ref().filter(|root| root.is_relative()) {
                    execution_search.insert(0, export_root.join(root));
                }
                execution_search.insert(0, export_root);
            } else {
                crate::tangle::execution_exports(input, &cwd)?;
            }
        }
        Ok(Self {
            evidence: vec![],
            cwd,
            base,
            timeout,
            cmd,
            search,
            execution_search,
            bytecode_prefix: None,
            chain: HashMap::new(),
            cache,
            cache_path,
            mode,
            salts,
            interval: 0,
            missing_frozen_assets: RefCell::default(),
            cancelled,
        })
    }

    #[cfg(windows)]
    fn windows_interpreter(&self, command: &[String]) -> Option<PathBuf> {
        let find = |name: &Path| {
            let path = if name.extension().is_none() {
                name.with_extension("exe")
            } else {
                name.to_owned()
            };
            // Store app execution aliases are empty reparse files. They
            // cannot identify the interpreter that will run in this revision.
            let executable = |path: &Path| {
                path.metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() != 0)
            };
            if name.is_absolute() || name.components().count() > 1 {
                let path = self.cwd.join(path);
                return executable(&path).then_some(path);
            }
            let paths = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&paths)
                .map(|dir| self.cwd.join(dir).join(&path))
                .find(|path| executable(path))
        };

        find(Path::new(&command[0])).or_else(|| {
            // A standard Windows Python installation can expose python.exe
            // without a python3.exe alias. Keep the legacy command tokens
            // for the program driver and the frozen cache key.
            (command == ["python3", "-"])
                .then(|| find(Path::new("python")))
                .flatten()
        })
    }

    fn interpreter(&self, language: &str) -> Result<Option<InterpreterInput>> {
        let Some(command) = self.cmd.get(language) else {
            return Ok(None);
        };
        #[cfg(windows)]
        let lookup = self.windows_interpreter(command);
        #[cfg(not(windows))]
        let lookup = {
            let bin = Path::new(&command[0]);
            if bin.is_absolute() || bin.components().count() > 1 {
                Some(self.cwd.join(bin))
            } else {
                let paths = std::env::var_os("PATH").unwrap_or_default();
                std::env::split_paths(&paths)
                    .map(|path| self.cwd.join(path).join(bin))
                    .find(|path| is_executable(path))
            }
        };
        let Some(lookup) = lookup else {
            return Ok(None);
        };
        let executable = lookup.canonicalize()?;
        let digest = executable_digest(&executable)?;
        Ok(Some(InterpreterInput {
            command: command.clone(),
            import_paths: self.execution_search.clone(),
            lookup,
            executable,
            digest,
        }))
    }

    pub(crate) fn reset(&mut self) {
        self.chain.clear();
        self.interval += 1;
    }

    pub(crate) fn run(
        &mut self,
        code: &Code,
        input: &Input,
        warnings: &mut Vec<String>,
    ) -> Result<String> {
        let loc = code
            .origin
            .as_ref()
            .map(|origin| location(input, origin))
            .unwrap_or_default();
        self.run_cell(code, input, warnings, &loc)
            .map_err(|error| format!("{loc}{}: {error}", code.language).into())
    }

    fn run_cell(
        &mut self,
        code: &Code,
        input: &Input,
        warnings: &mut Vec<String>,
        loc: &str,
    ) -> Result<String> {
        let cmd = self
            .cmd
            .get(&code.language)
            .ok_or("no interpreter configured")?;
        if code.continuation && !self.chain.contains_key(&code.language) {
            warnings.push(format!(
                "{loc}`continue` block has no earlier {} block in this file to continue",
                code.language
            ));
        }
        let mut chain = if code.continuation {
            self.chain.get(&code.language).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        let driven = cmd == &["python3", "-"];
        let program_for = |chain: &[String], source: &str| {
            if driven {
                let driver = DRIVER
                    .strip_suffix("_scriptorium_driver(%r, %r)\n")
                    .unwrap();
                format!(
                    "{driver}_scriptorium_driver({}, {})\n",
                    list_repr(chain),
                    repr(source)
                )
            } else if chain.is_empty() {
                source.to_owned()
            } else {
                format!(
                    "{}\nprint({}, end='')\n{source}",
                    chain.join("\n"),
                    repr(MARK)
                )
            }
        };
        let program = program_for(&chain, &code.source);
        let paths = self
            .search
            .iter()
            .map(|path| path.to_str().ok_or("non-UTF-8 import path"))
            .collect::<std::result::Result<Vec<_>, _>>()?
            .join("|");
        let salt = self
            .salts
            .as_ref()
            .and_then(|salts| salts.get(self.interval))
            .map_or("", String::as_str);
        let interpreter = cmd.join(" ");
        let key_for =
            |program: &str| sha(format!("{interpreter}{paths}{salt}\0{program}").as_bytes());
        let key = key_for(&program);
        let mapped = input.sha256.is_some();
        let ordinal = self.evidence.len();
        let policy = input
            .freeze_policy
            .as_ref()
            .map(|value| &value["cells"][ordinal]);
        if mapped {
            let origin = code
                .origin
                .as_ref()
                .ok_or("Missing executable block origin")?;
            let source = &input.sources[origin.occurrence];
            let path = source
                .path
                .strip_prefix(&input.asset_base)
                .or_else(|_| source.path.strip_prefix(input.path.parent().unwrap()))?;
            let identity = json!({
                "block": ordinal, "path": path.to_str().ok_or("Invalid source path")?.replace('\\', "/"),
                "occurrence": origin.occurrence, "line": origin.first_line,
                "file_sha256": source.sha256, "source_sha256": sha(code.source.as_bytes()),
            });
            let fingerprint = json!({
                "identity": identity, "cache_key": key, "program_sha256": sha(program.as_bytes()),
                "chain_sha256": sha(&serde_json::to_vec(&chain)?), "interpreter":cmd,
                "parameters_sha256": sha(&serde_json::to_vec(&input.metadata.get("execute"))?),
                "input_sha256": input.sha256,
            });
            let mut cell = json!({"fingerprint":fingerprint,"status":"missing_result"});
            if let Some(entry) = policy
                && entry.get("source_only").is_some()
            {
                if entry["identity"] == identity
                    && entry["source_only"]
                        .as_str()
                        .is_some_and(|reason| !reason.trim().is_empty())
                {
                    cell["status"] = json!("source_only");
                    cell["reason"] = entry["source_only"].clone();
                    self.evidence.push(cell);
                    chain.push(code.source.clone());
                    self.chain.insert(code.language.clone(), chain);
                    return Ok(
                        "<p class=\"source-only\">The edition omits this result by request.</p>"
                            .into(),
                    );
                }
                cell["status"] = json!("invalid_exception");
            }
            self.evidence.push(cell);
        }
        let result = if self.mode == Execution::Frozen {
            let cached = self.cache.get(&key).or_else(|| {
                // The Python footnote pass collapsed blank lines across the whole source,
                // including the newline that ends a fence's opening line, before hashing.
                // Try those keys only for legacy entries. Native execution and echo keep the
                // original bytes, and exact entries always take precedence.
                let normalized_source = legacy_source(&code.source);
                let legacy_chain = chain
                    .iter()
                    .map(|cell| legacy_source(cell))
                    .collect::<Vec<_>>();
                let legacy_key = key_for(&program_for(&legacy_chain, &normalized_source));
                self.cache
                    .get(&legacy_key)
                    .filter(|value| value.get("dependencies").is_none())
            });
            let Some((cached, result)) =
                cached.and_then(|value| CellResult::cached(value).map(|result| (value, result)))
            else {
                warnings.push(format!(
                    "{loc}{} block not run yet, so it has no output",
                    code.language
                ));
                chain.push(code.source.clone());
                self.chain.insert(code.language.clone(), chain);
                return Ok(String::new());
            };
            let mut verified = false;
            if mapped {
                let cell = self.evidence.last_mut().unwrap();
                cell["result_sha256"] = json!(sha(&serde_json::to_vec(cached)?));
                if cell["status"] != "invalid_exception" {
                    let status = if result.failed {
                        "execution_failed"
                    } else if result.stdout.trim().is_empty() {
                        "empty_result"
                    } else if let Some(entry) = policy {
                        if entry["fingerprint"] != cell["fingerprint"]
                            || entry["result_sha256"] != cell["result_sha256"]
                            || !self.cache.contains_key(&key)
                        {
                            "fingerprint_mismatch"
                        } else if !["inputs", "dependencies", "outputs"]
                            .iter()
                            .all(|field| verify_files(&self.base, &entry[*field]))
                        {
                            "unverified_dependencies"
                        } else {
                            for field in ["inputs", "dependencies", "outputs"] {
                                cell[field] = entry[field].clone();
                            }
                            verified = true;
                            "verified"
                        }
                    } else {
                        "unverified_dependencies"
                    };
                    cell["status"] = json!(status);
                }
            }
            if !verified && cached.get("dependencies").is_some() {
                warnings.push(format!(
                    "{loc}{} block uses cached output with unverified external dependencies",
                    code.language
                ));
            }
            result
        } else {
            // A timestamp-based bytecode cache can retain an import after a
            // same-size edit in the same second. Read source through an unused
            // bytecode prefix and suppress writes for this evaluation session.
            if self.bytecode_prefix.is_none() {
                self.bytecode_prefix = Some(execution_directory(&self.base)?);
            }
            let result = subprocess(self, cmd, &program, driven)?;
            self.cache.insert(
                key.clone(),
                json!({"stdout":result.stdout, "stderr":result.stderr, "failed":result.failed,
                "dependencies": "unknown"}),
            );
            if mapped {
                let cell = self.evidence.last_mut().unwrap();
                cell["result_sha256"] = json!(sha(&serde_json::to_vec(&self.cache[&key])?));
                cell["status"] = json!(if result.failed {
                    "execution_failed"
                } else {
                    "live"
                });
            }
            fs::create_dir_all(self.cache_path.parent().unwrap())?;
            atomic_bytes(&self.cache_path, &serde_json::to_vec(&self.cache)?)?;
            result
        };
        if !result.failed {
            chain.push(code.source.clone());
        }
        self.chain.insert(code.language.clone(), chain);
        self.display(result, code, warnings, loc)
    }

    fn display(
        &self,
        result: CellResult,
        code: &Code,
        warnings: &mut Vec<String>,
        loc: &str,
    ) -> Result<String> {
        if result.stdout.trim().is_empty() && !result.failed {
            return Ok(String::new());
        }
        let mut chunks = Vec::new();
        let mut remainder = result.stdout.as_str();
        while let Some((before, after)) = remainder.split_once(BUNDLE) {
            let Some((bundle, rest)) = after.split_once("\0\n") else {
                break;
            };
            chunks.push((before, Some(serde_json::from_str::<Json>(bundle)?)));
            remainder = rest;
        }
        chunks.push((remainder, None));
        if result.failed || code.output == "code" {
            let mut plain = String::new();
            for (text, bundle) in chunks {
                plain.push_str(text);
                if let Some(bundle) = bundle {
                    plain.push_str(bundle["data"]["text/plain"].as_str().unwrap_or(""));
                    plain.push('\n');
                }
            }
            if result.failed {
                if !plain.is_empty() && !plain.ends_with('\n') {
                    plain.push('\n');
                }
                return Ok(format!(
                    "<pre class=\"output error\">{}<span class=\"stderr\">{}</span></pre>",
                    escape(&plain),
                    escape(&result.stderr)
                ));
            }
            return Ok(format!("<pre class=\"output\">{}</pre>", escape(&plain)));
        }
        let count = chunks.iter().filter(|(_, bundle)| bundle.is_some()).count();
        if count != 1 && (code.caption.is_some() || code.id.is_some()) {
            warnings.push(format!(
                "{loc}caption= and id= apply to exactly one display bundle; found {count}"
            ));
        }
        let mut markdown = String::new();
        for (text, bundle) in chunks {
            markdown.push_str(text);
            if let Some(bundle) = bundle {
                markdown.push_str(&self.place(&bundle, code, count == 1, warnings, loc)?);
            }
        }
        Ok(markdown)
    }

    fn place(
        &self,
        bundle: &Json,
        code: &Code,
        fallback: bool,
        warnings: &mut Vec<String>,
        loc: &str,
    ) -> Result<String> {
        let data = &bundle["data"];
        if let Some(markdown) = data["text/markdown"].as_str() {
            return Ok(format!("{markdown}\n\n"));
        }
        let meta = &bundle["metadata"];
        let caption = meta["caption"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or(if fallback {
                code.caption.as_deref()
            } else {
                None
            })
            .unwrap_or("");
        let ident = meta["id"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or(if fallback { code.id.as_deref() } else { None })
            .unwrap_or("");
        let mut image = None;
        let mut audio = None;
        for (mime, sub, ext) in [
            ("image/svg+xml", "img", "svg"),
            ("image/png", "img", "png"),
            ("audio/mpeg", "audio", "mp3"),
            ("audio/wav", "audio", "wav"),
        ] {
            let slot = if sub == "img" { &mut image } else { &mut audio };
            if slot.is_some() {
                continue;
            }
            let Some(value) = data[mime].as_str() else {
                continue;
            };
            let bytes = if ext == "svg" {
                value.as_bytes().to_vec()
            } else {
                STANDARD.decode(value)?
            };
            let mut slug = String::new();
            for ch in caption.to_lowercase().chars() {
                if ch.is_ascii_alphanumeric() {
                    slug.push(ch);
                } else if !slug.is_empty() && !slug.ends_with('-') {
                    slug.push('-');
                }
                if slug.len() == 60 {
                    break;
                }
            }
            let slug = slug.trim_end_matches('-');
            let slug = if slug.is_empty() { "view" } else { slug };
            let rel = format!("build/{sub}/{slug}-{}.{ext}", &sha(&bytes)[..8]);
            let path = self.cwd.join(&rel);
            let valid = fs::read(&path).is_ok_and(|existing| existing == bytes);
            if !valid && self.mode == Execution::Frozen {
                self.missing_frozen_assets.borrow_mut().push(path);
                warnings.push(format!("{loc}missing or changed generated asset {rel}"));
                continue;
            }
            if !valid {
                fs::create_dir_all(path.parent().unwrap())?;
                atomic_bytes(&path, &bytes)?;
            }
            *slot = Some(asset_url(&self.base, &path)?);
        }
        let figure = image.is_some() || audio.is_some();
        if figure {
            let id = if ident.is_empty() {
                String::new()
            } else if ident.starts_with("fig-") || ident.starts_with("aud-") {
                format!(" id=\"{}\"", escape(ident))
            } else {
                format!(
                    " id=\"{}-{}\"",
                    if image.is_some() { "fig" } else { "aud" },
                    escape(ident)
                )
            };
            let mut html = format!("\n<figure class=\"view\"{id}>");
            if let Some(image) = image {
                html.push_str(&format!(
                    "<img src=\"{}\" alt=\"{}\">",
                    escape(&image),
                    escape(caption)
                ));
            }
            if let Some(audio) = audio {
                html.push_str(&format!(
                    "<audio controls preload=\"none\" src=\"{}\"></audio>",
                    escape(&audio)
                ));
            }
            if !caption.is_empty() {
                html.push_str(&format!("<figcaption>{}</figcaption>", escape(caption)));
            }
            html.push_str("</figure>\n\n");
            return Ok(html);
        }
        if let Some(html) = data["text/html"].as_str() {
            return Ok(format!("\n{html}\n\n"));
        }
        Ok(format!(
            "\n<pre class=\"output\">{}</pre>\n\n",
            escape(data["text/plain"].as_str().unwrap_or(""))
        ))
    }
}

fn asset_url(base: &Path, path: &Path) -> Result<String> {
    let url = url::Url::from_file_path(path).map_err(|_| "invalid generated asset path")?;
    let base = url::Url::from_directory_path(base).map_err(|_| "invalid publication path")?;
    Ok(base.make_relative(&url).unwrap_or_else(|| url.into()))
}

fn location(input: &Input, origin: &Origin) -> String {
    format!(
        "{}:{}: ",
        input.sources[origin.occurrence].path.display(),
        origin.first_line
    )
}

static TEMP: AtomicU64 = AtomicU64::new(0);

fn execution_directory(base: &Path) -> io::Result<PathBuf> {
    let parent = base.join(".scriptorium");
    fs::create_dir_all(&parent)?;
    loop {
        let n = TEMP.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("execution-{}-{n}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

fn scratch(dir: &Path) -> io::Result<(PathBuf, File)> {
    loop {
        let n = TEMP.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".scriptorium-cell-{}-{n}", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

use std::io;

fn atomic_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (temporary, mut file) = scratch(path.parent().unwrap())?;
    let result = file
        .write_all(bytes)
        .and_then(|()| fs::rename(&temporary, path));
    let _ = fs::remove_file(temporary);
    result
}

fn subprocess(
    session: &Session,
    cmd: &[String],
    program: &str,
    driven: bool,
) -> Result<CellResult> {
    let cwd = &session.cwd;
    let search = &session.execution_search;
    let bytecode_prefix = session
        .bytecode_prefix
        .as_deref()
        .expect("cell bytecode directory");
    let timeout = session.timeout;
    let cancelled = || {
        session
            .cancelled
            .as_ref()
            .is_some_and(|active| active.load(Ordering::Relaxed))
    };
    if cancelled() {
        return Err("preview execution was cancelled".into());
    }
    let mut files = Vec::new();
    let result = (|| {
        for _ in 0..3 {
            files.push(scratch(cwd)?);
        }
        files[0].1.write_all(program.as_bytes())?;
        files[0].1.rewind()?;
        #[cfg(windows)]
        let executable = session
            .windows_interpreter(cmd)
            .ok_or_else(|| format!("interpreter {:?} not found", cmd[0]))?;
        #[cfg(windows)]
        let mut command = Command::new(executable);
        #[cfg(not(windows))]
        let mut command = Command::new(&cmd[0]);
        command
            .args(&cmd[1..])
            .current_dir(cwd)
            .env("PYTHONPYCACHEPREFIX", bytecode_prefix)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::from(files[0].1.try_clone()?))
            .stdout(Stdio::from(files[1].1.try_clone()?))
            .stderr(Stdio::from(files[2].1.try_clone()?));
        if !search.is_empty() {
            let mut paths = search.to_vec();
            if let Some(existing) = std::env::var_os("PYTHONPATH").filter(|p| !p.is_empty()) {
                paths.extend(std::env::split_paths(&existing));
            }
            command.env("PYTHONPATH", std::env::join_paths(paths)?);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn()?;
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if cancelled() || start.elapsed() >= timeout {
                #[cfg(unix)]
                unsafe {
                    // The child was placed in a new group whose ID is its PID.
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                child.wait()?;
                if cancelled() {
                    return Err("preview execution was cancelled".into());
                }
                return Err(format!("block timed out after {}s", timeout.as_secs_f64()).into());
            }
            thread::sleep(Duration::from_millis(5));
        };
        let read = |file: &mut File| -> io::Result<String> {
            file.rewind()?;
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
        };
        let mut stdout = read(&mut files[1].1)?;
        if !driven && let Some((_, cell)) = stdout.split_once(MARK) {
            stdout = cell.to_owned();
        }
        let failed = !status.success();
        let stderr = if failed {
            read(&mut files[2].1)?
        } else {
            String::new()
        };
        Ok(CellResult {
            stdout,
            stderr,
            failed,
        })
    })();
    for (path, file) in files {
        drop(file);
        let _ = fs::remove_file(path);
    }
    result
}
