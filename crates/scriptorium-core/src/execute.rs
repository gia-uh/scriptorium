//! Execute cells in fresh subprocesses and read the legacy freeze cache.
use crate::{Code, Input, Origin, Result, escape, scalar};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const DRIVER: &str = include_str!("cell_driver.py");
const MARK: &str = "\0SCRIPTORIUM_CELL\0";
const BUNDLE: &str = "\0SCRIPTORIUM_BUNDLE\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Execution {
    Run,
    Frozen,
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
        let mut search = Vec::new();
        if let Some(root) = &input.code_root {
            search.push(crate::tangle::directory(&base.join(root))?);
        }
        if let Some(paths) = get("pythonpath") {
            for path in paths
                .as_sequence()
                .ok_or("execute.pythonpath must be a sequence")?
            {
                search.push(crate::tangle::directory(
                    &base.join(path.as_str().ok_or("expected an import path")?),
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
        })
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
        self.run_cell(code, warnings, &loc)
            .map_err(|error| format!("{loc}{}: {error}", code.language).into())
    }

    fn run_cell(&mut self, code: &Code, warnings: &mut Vec<String>, loc: &str) -> Result<String> {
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
        let program = if driven {
            let driver = DRIVER
                .strip_suffix("_scriptorium_driver(%r, %r)\n")
                .unwrap();
            format!(
                "{driver}_scriptorium_driver({}, {})\n",
                list_repr(&chain),
                repr(&code.source)
            )
        } else if chain.is_empty() {
            code.source.clone()
        } else {
            format!(
                "{}\nprint({}, end='')\n{}",
                chain.join("\n"),
                repr(MARK),
                code.source
            )
        };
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
        let key = sha(format!("{}{paths}{salt}\0{program}", cmd.join(" ")).as_bytes());
        let result = if self.mode == Execution::Frozen {
            let Some(result) = self.cache.get(&key).and_then(CellResult::cached) else {
                warnings.push(format!(
                    "{loc}{} block not run yet, so it has no output",
                    code.language
                ));
                chain.push(code.source.clone());
                self.chain.insert(code.language.clone(), chain);
                return Ok(String::new());
            };
            if self.cache[&key].get("dependencies").is_some() {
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
            let result = subprocess(
                cmd,
                &program,
                &self.cwd,
                &self.execution_search,
                self.bytecode_prefix.as_deref().unwrap(),
                self.timeout,
                driven,
            )?;
            self.cache.insert(
                key,
                json!({"stdout":result.stdout, "stderr":result.stderr, "failed":result.failed,
                "dependencies": "unknown"}),
            );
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
            .or_else(|| {
                if fallback {
                    code.caption.as_deref()
                } else {
                    None
                }
            })
            .unwrap_or("");
        let ident = meta["id"]
            .as_str()
            .filter(|v| !v.is_empty())
            .or_else(|| if fallback { code.id.as_deref() } else { None })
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
    cmd: &[String],
    program: &str,
    cwd: &Path,
    search: &[PathBuf],
    bytecode_prefix: &Path,
    timeout: Duration,
    driven: bool,
) -> Result<CellResult> {
    let mut files = Vec::new();
    let result = (|| {
        for _ in 0..3 {
            files.push(scratch(cwd)?);
        }
        files[0].1.write_all(program.as_bytes())?;
        files[0].1.rewind()?;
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
            if start.elapsed() >= timeout {
                #[cfg(unix)]
                unsafe {
                    // The child was placed in a new group whose ID is its PID.
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                child.wait()?;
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
        if !driven {
            if let Some((_, cell)) = stdout.split_once(MARK) {
                stdout = cell.to_owned();
            }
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
