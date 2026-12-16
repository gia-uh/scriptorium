use crate::{
    Result, scalar,
    source::{self, mapping},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_yaml::{Mapping, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use url::Url;

static PACKAGED: LazyLock<BTreeMap<PathBuf, Vec<u8>>> = LazyLock::new(|| {
    let archive = include_bytes!("../resources/themes.tar.gz");
    tar::Archive::new(flate2::read::GzDecoder::new(archive.as_slice()))
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let path: PathBuf = entry.path().unwrap().components().collect();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (path.strip_prefix(".").unwrap_or(&path).to_owned(), bytes)
        })
        .collect()
});

pub(crate) fn browser_resource(path: &str) -> &'static str {
    std::str::from_utf8(&PACKAGED[Path::new(path)]).expect("packaged browser asset must be UTF-8")
}

#[derive(Debug, Default)]
pub struct Theme {
    pub css: String,
    pub metadata: Mapping,
    pub variables: Mapping,
    pub components: BTreeMap<String, String>,
    pub masters: BTreeMap<String, String>,
    pub hints: Mapping,
    pub dependencies: Vec<PathBuf>,
}

fn local(name: &str) -> bool {
    name.contains('/') || name.starts_with(['.', '~'])
}

static CSS_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"url\(\s*(?:"([^"]+)"|'([^']+)'|([^)'"]+))\s*\)"#).unwrap());

pub(crate) fn external(url: &str) -> bool {
    url.starts_with(['#', '/']) || Url::parse(url).is_ok()
}

pub(crate) fn mime(url: &str) -> &'static str {
    match url
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

pub(crate) fn file_url(base: &Path, relative: &str) -> Result<Url> {
    let parent = Url::from_directory_path(base).map_err(|_| "invalid local asset base")?;
    Ok(parent.join(relative)?)
}

pub(crate) fn rewrite_urls(
    css: &str,
    mut transform: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<String> {
    let mut css_out = String::new();
    let mut cursor = 0;
    for capture in CSS_URL.captures_iter(css) {
        let span = capture.get(0).unwrap();
        let url = capture
            .iter()
            .skip(1)
            .flatten()
            .next()
            .unwrap()
            .as_str()
            .trim();
        if let Some(replacement) = transform(url)? {
            css_out.push_str(&css[cursor..span.start()]);
            css_out.push_str(&format!("url('{}", replacement.replace('\'', "%27")));
            css_out.push_str("')");
            cursor = span.end();
        }
    }
    css_out.push_str(&css[cursor..]);
    Ok(css_out)
}

fn css_urls(css: &str, root: &Path, builtin: bool, deps: &mut Vec<PathBuf>) -> Result<String> {
    rewrite_urls(css, |url| {
        if external(url) {
            return Ok(None);
        }
        let replacement = if builtin {
            let reference = root.join(url);
            let bytes = PACKAGED
                .get(&reference)
                .ok_or_else(|| format!("unknown packaged resource {}", reference.display()))?;
            format!("data:{};base64,{}", mime(url), STANDARD.encode(bytes))
        } else {
            let url = file_url(root, url)?;
            if let Ok(path) = url.to_file_path() {
                deps.push(path);
            }
            url.to_string()
        };
        Ok(Some(replacement))
    })
}

/// Turn theme file URLs into staged-root paths or embed resources from a selected external theme.
pub(crate) fn print_css(theme: &Theme, base: &Path) -> Result<String> {
    rewrite_urls(&theme.css, |url| {
        if !url.starts_with("file:") {
            return Ok(None);
        }
        let parsed = Url::parse(url)?;
        let path = parsed
            .to_file_path()
            .map_err(|_| format!("invalid theme resource {url:?}"))?;
        if let Ok(relative) = path.strip_prefix(base) {
            let root = Url::from_directory_path(base).map_err(|_| "invalid print resource base")?;
            if let Some(relative) = root.make_relative(&parsed) {
                return Ok(Some(format!("/{relative}")));
            }
            return Err(format!("invalid staged theme path {}", relative.display()).into());
        }
        if !theme.dependencies.contains(&path) {
            return Err(format!("unstaged theme resource {url:?}").into());
        }
        Ok(Some(format!(
            "data:{};base64,{}",
            mime(parsed.path()),
            STANDARD.encode(fs::read(path)?)
        )))
    })
}

impl Theme {
    pub fn load(name: &str, base: &Path) -> Result<Self> {
        let mut theme = Self::default();
        theme.layer(name, base, &mut HashSet::new())?;
        Ok(theme)
    }

    fn layer(&mut self, name: &str, base: &Path, seen: &mut HashSet<PathBuf>) -> Result<()> {
        let builtin = !local(name);
        let root = if builtin {
            PathBuf::from(name)
        } else if let Some(relative) = name.strip_prefix("~/") {
            PathBuf::from(std::env::var_os("HOME").ok_or("HOME is unset")?)
                .join(relative)
                .canonicalize()?
        } else {
            base.join(name).canonicalize()?
        };
        if !seen.insert(root.clone()) {
            return Err(format!("theme inheritance cycle at {}", root.display()).into());
        }
        let config = root.join("theme.yml");
        let text = if builtin {
            String::from_utf8(
                PACKAGED
                    .get(&config)
                    .ok_or_else(|| format!("unknown theme {name:?}"))?
                    .clone(),
            )?
        } else {
            self.dependencies.push(config.clone());
            source::read(&config)?
        };
        let mut meta = source::yaml(&text)?;
        if let Some(parent) = meta
            .remove("extends")
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            self.layer(&parent, &root, seen)?;
        }
        let css = root.join("styles.css");
        let css = if builtin {
            PACKAGED
                .get(&css)
                .map(|v| String::from_utf8(v.clone()))
                .transpose()?
        } else if css.is_file() {
            self.dependencies.push(css.clone());
            Some(source::read(&css)?)
        } else {
            None
        };
        if let Some(css) = css {
            self.css.push('\n');
            self.css
                .push_str(&css_urls(&css, &root, builtin, &mut self.dependencies)?);
        }
        for (dir, store) in [
            ("components", &mut self.components),
            ("masters", &mut self.masters),
        ] {
            let directory = root.join(dir);
            if builtin {
                for (file, bytes) in PACKAGED
                    .iter()
                    .filter(|(p, _)| p.parent() == Some(&directory))
                {
                    if file.extension().is_some_and(|ext| ext == "html") {
                        store.insert(
                            file.file_stem().unwrap().to_string_lossy().into(),
                            std::str::from_utf8(bytes)?.trim().to_owned(),
                        );
                    }
                }
            } else if directory.is_dir() {
                for entry in fs::read_dir(directory)? {
                    let path = entry?.path();
                    if path.extension().is_some_and(|ext| ext == "html") {
                        store.insert(
                            path.file_stem().unwrap().to_string_lossy().into(),
                            source::read(&path)?.trim().to_owned(),
                        );
                        self.dependencies.push(path);
                    }
                }
            }
        }
        self.variables.extend(mapping(&meta, "vars")?);
        self.hints.extend(mapping(&meta, "components")?);
        for key in ["vars", "components"] {
            meta.remove(key);
        }
        for key in ["page", "masters", "html-refs"] {
            if meta.contains_key(key) {
                let mut merged = mapping(&self.metadata, key)?;
                merged.extend(mapping(&meta, key)?);
                meta.insert(key.into(), merged.into());
            }
        }
        self.metadata.extend(meta);
        Ok(())
    }
}

static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{\s*([#/])?([\w.-]+)\s*\}\}").unwrap());

pub fn template(text: &str, values: &Mapping) -> String {
    let mut out = String::new();
    let mut cursor = 0;
    while let Some(c) = TOKEN.captures_at(text, cursor) {
        let token = c.get(0).unwrap();
        out.push_str(&text[cursor..token.start()]);
        cursor = token.end();
        let key = &c[2];
        if c.get(1).is_some_and(|m| m.as_str() == "#") {
            let mut depth = 1;
            let closing = TOKEN.captures_iter(&text[cursor..]).find(|inner| {
                match inner.get(1).map(|m| m.as_str()) {
                    Some("#") => depth += 1,
                    Some("/") => depth -= 1,
                    _ => {}
                }
                depth == 0 && &inner[2] == key
            });
            if let Some(closing) = closing {
                let closing = closing.get(0).unwrap();
                let body = &text[cursor..cursor + closing.start()];
                cursor += closing.end();
                match values.get(key) {
                    Some(Value::Sequence(items)) => {
                        for (i, item) in items.iter().enumerate() {
                            let mut scope = values.clone();
                            scope.insert("_n".into(), (i + 1).into());
                            if let Some(properties) = item.as_mapping() {
                                scope.extend(properties.clone());
                            } else {
                                scope.insert(".".into(), item.clone());
                            }
                            out.push_str(&template(body, &scope));
                        }
                    }
                    Some(value)
                        if !value.is_null()
                            && value.as_bool() != Some(false)
                            && !scalar(value).trim().is_empty() =>
                    {
                        out.push_str(&template(body, values))
                    }
                    _ => {}
                }
            } else {
                out.push_str(token.as_str());
            }
        } else if let Some(value) = values.get(key) {
            out.push_str(&scalar(value));
        }
    }
    out.push_str(&text[cursor..]);
    out
}
