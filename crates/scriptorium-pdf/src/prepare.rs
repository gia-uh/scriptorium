use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use cssparser::{Delimiter, ParseError, ParseErrorKind, Parser, Token};
use html5ever::tendril::TendrilSink;
use html5ever::{Attribute, QualName, local_name, ns};
use markup5ever_rcdom::{Handle, Node, NodeData, RcDom, SerializableHandle};
use percent_encoding::percent_decode_str;
use tempfile::TempDir;

use crate::{PrintInput, RenderError, font_identity};

pub(super) struct Prepared {
    pub html: String,
    pub directory: TempDir,
    pub font_css: String,
    pub document_path: String,
}

struct Staging {
    root: PathBuf,
    directory: TempDir,
    staged: HashMap<(String, Kind), String>,
    font_names: HashMap<String, String>,
    active: HashSet<String>,
    next_file: usize,
    svg_depth: usize,
    fallback: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Asset,
    Css,
    Font,
}

fn path_error(path: &str) -> RenderError {
    RenderError::InvalidPath(path.to_owned())
}

fn check_path(path: &str) -> Result<(), RenderError> {
    if path.split('/').any(|part| {
        part.is_empty() || matches!(part, "." | "..") || part.contains(['\\', ':', '\0'])
    }) {
        return Err(path_error(path));
    }
    Ok(())
}

fn resource_error(referrer: &str, url: &str, reason: impl Into<String>) -> RenderError {
    RenderError::Resource {
        referrer: referrer.into(),
        url: url.into(),
        reason: reason.into(),
    }
}

fn data_url(url: &str) -> bool {
    url.get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case("data:"))
}

impl Staging {
    fn logical_path(&self, referrer: &str, url: &str) -> Result<String, RenderError> {
        let path = url.split(['?', '#']).next().unwrap_or_default();
        if path.as_bytes().iter().enumerate().any(|(index, byte)| {
            *byte == b'%'
                && !path
                    .as_bytes()
                    .get(index + 1..index + 3)
                    .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        }) {
            return Err(resource_error(referrer, url, "invalid percent escape"));
        }
        let decoded = percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| resource_error(referrer, url, "path is not UTF-8"))?;
        if decoded.is_empty() || decoded.starts_with("//") || decoded.contains(['\\', ':', '\0']) {
            return Err(resource_error(
                referrer,
                url,
                "expected a local staged resource",
            ));
        }
        let mut parts = Vec::new();
        if !decoded.starts_with('/') {
            parts.extend(referrer.split('/'));
            parts.pop();
        }
        for part in decoded.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop().ok_or_else(|| {
                        resource_error(referrer, url, "path escapes the staged root")
                    })?;
                }
                _ => parts.push(part),
            }
        }
        Ok(parts.join("/"))
    }

    fn read(&self, logical: &str, referrer: &str, url: &str) -> Result<Vec<u8>, RenderError> {
        const LIMIT: u64 = 128 << 20;
        let unavailable = || resource_error(referrer, url, "unavailable inside the staged root");
        let path = self
            .root
            .join(logical)
            .canonicalize()
            .map_err(|_| unavailable())?;
        if !path.starts_with(&self.root) || !path.is_file() {
            return Err(unavailable());
        }
        let file = fs::File::open(path).map_err(|_| unavailable())?;
        let mut bytes = Vec::new();
        file.take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unavailable())?;
        if bytes.len() as u64 > LIMIT {
            return Err(resource_error(referrer, url, "resource exceeds 128 MiB"));
        }
        Ok(bytes)
    }

    fn write(&mut self, bytes: &[u8], extension: &str) -> Result<String, RenderError> {
        let name = format!("asset-{}.{}", self.next_file, extension);
        self.next_file += 1;
        fs::write(self.directory.path().join(&name), bytes)?;
        Ok(name)
    }

    fn stage(&mut self, referrer: &str, url: &str, kind: Kind) -> Result<String, RenderError> {
        let url = url.trim();
        if url.starts_with('#') {
            return Ok(url.into());
        }
        if data_url(url) && kind != Kind::Css {
            let data = data_url::DataUrl::process(url)
                .map_err(|_| resource_error(referrer, url, "invalid data URL"))?;
            if kind == Kind::Asset && data.mime_type().matches("image", "svg+xml") {
                let (bytes, _) = data
                    .decode_to_vec()
                    .map_err(|_| resource_error(referrer, url, "invalid data URL"))?;
                let (svg, changed) = self.svg(bytes, referrer, referrer, url)?;
                if changed {
                    return Ok(with_fragment(&self.write(&svg, "svg")?, url));
                }
            }
            return Ok(url.into());
        }
        if data_url(url) {
            let bytes = decode_data(referrer, url)?;
            let css = self.css_bytes(bytes, referrer, referrer, url)?;
            return self.write(css.as_bytes(), "css");
        }

        let logical = self.logical_path(referrer, url)?;
        let key = (logical.clone(), kind);
        if let Some(name) = self.staged.get(&key) {
            return Ok(with_fragment(name, url));
        }

        let bytes = self.read(&logical, referrer, url)?;
        let (bytes, extension) = match kind {
            Kind::Css => (
                self.css_bytes(bytes, &logical, referrer, url)?.into_bytes(),
                "css",
            ),
            Kind::Asset
                if Path::new(&logical)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("svg")) =>
            {
                if !self.active.insert(logical.clone()) {
                    return Err(resource_error(referrer, url, "cyclic SVG reference"));
                }
                let svg = self.svg(bytes, &logical, referrer, url);
                self.active.remove(&logical);
                (svg?.0, "svg")
            }
            _ => (bytes, "bin"),
        };
        let mut postscript = font_identity::postscript_name(&bytes);
        let mut derivative = None;
        if let Some(original) = &postscript
            && let Some(previous) = self.font_names.get(original)
            && fs::read(self.directory.path().join(previous))? != bytes
        {
            let prefix = &original[..original.len().min(42)];
            let alias = (self.next_file..)
                .map(|index| format!("{prefix}-Scriptorium-{index}"))
                .find(|candidate| !self.font_names.contains_key(candidate))
                .expect("render staging has a finite number of fonts");
            derivative = font_identity::with_postscript_name(bytes.clone(), &alias);
            if derivative.is_some() {
                postscript = Some(alias);
            }
        }
        let name = self.write(derivative.as_deref().unwrap_or(&bytes), extension)?;
        if let Some(postscript) = postscript {
            self.font_names
                .entry(postscript)
                .or_insert_with(|| name.clone());
        }
        let reference = with_fragment(&name, url);
        self.staged.insert(key, name);
        Ok(reference)
    }

    fn svg(
        &mut self,
        bytes: Vec<u8>,
        logical: &str,
        referrer: &str,
        url: &str,
    ) -> Result<(Vec<u8>, bool), RenderError> {
        if self.svg_depth >= 32 {
            return Err(resource_error(
                referrer,
                url,
                "excessively nested SVG resources",
            ));
        }
        let source = String::from_utf8(bytes)
            .map_err(|_| resource_error(referrer, url, "SVG is not UTF-8"))?;
        let dom = xml5ever::driver::parse_document(RcDom::default(), Default::default())
            .one(source.as_str());
        self.svg_depth += 1;
        let changed = self.html_node(&dom.document, logical);
        self.svg_depth -= 1;
        let changed = changed?;
        if !changed {
            return Ok((source.into_bytes(), false));
        }
        let mut result = Vec::new();
        xml5ever::serialize::serialize(
            &mut result,
            &SerializableHandle::from(dom.document.clone()),
            Default::default(),
        )?;
        Ok((result, true))
    }

    fn css_bytes(
        &mut self,
        bytes: Vec<u8>,
        logical: &str,
        referrer: &str,
        url: &str,
    ) -> Result<String, RenderError> {
        if self.active.len() >= 128 || !self.active.insert(logical.into()) {
            return Err(resource_error(
                referrer,
                url,
                "cyclic or excessively nested stylesheet import",
            ));
        }
        let css = String::from_utf8(bytes)
            .map_err(|_| resource_error(referrer, url, "stylesheet is not UTF-8"));
        let result = css.and_then(|css| self.css(&css, logical, false));
        self.active.remove(logical);
        result
    }

    fn import(
        &mut self,
        referrer: &str,
        url: &str,
        conditions: &str,
    ) -> Result<String, RenderError> {
        let css = if data_url(url) {
            let bytes = decode_data(referrer, url)?;
            let css = String::from_utf8(bytes)
                .map_err(|_| resource_error(referrer, url, "stylesheet is not UTF-8"))?;
            self.css(&css, referrer, false)?
        } else {
            let logical = self.logical_path(referrer, url)?;
            let bytes = self.read(&logical, referrer, url)?;
            self.css_bytes(bytes, &logical, referrer, url)?
        };
        if conditions.is_empty() {
            return Ok(css);
        }
        let mut parser = Parser::new(conditions);
        if parser
            .try_parse(|p| p.expect_ident_matching("layer"))
            .is_ok()
            || parser
                .try_parse(|p| p.expect_function_matching("layer"))
                .is_ok()
            || parser
                .try_parse(|p| p.expect_function_matching("supports"))
                .is_ok()
        {
            return Err(resource_error(
                referrer,
                url,
                "unsupported conditional stylesheet import",
            ));
        }
        Ok(format!("@media {conditions} {{\n{css}\n}}"))
    }

    fn css(
        &mut self,
        css: &str,
        referrer: &str,
        declaration_block: bool,
    ) -> Result<String, RenderError> {
        let mut parser = Parser::new(css);
        let mut edits = Vec::new();
        self.css_tokens(&mut parser, referrer, &mut edits, declaration_block)
            .map_err(|error| match error.kind {
                ParseErrorKind::Custom(error) => error,
                _ => resource_error(referrer, referrer, "invalid CSS resource syntax"),
            })?;
        let mut out = css.to_owned();
        for (start, end, value) in edits.into_iter().rev() {
            out.replace_range(start..end, &value);
        }
        Ok(out)
    }

    fn css_tokens<'i>(
        &mut self,
        css: &mut Parser<'i>,
        referrer: &str,
        edits: &mut Vec<(usize, usize, String)>,
        add_fallback: bool,
    ) -> Result<(), ParseError<RenderError>> {
        let mut font_face = false;
        let mut family_value = false;
        let mut family_start = None;
        loop {
            let token_start = css.position();
            let start = token_start.byte_index();
            let Ok(token) = css.next_including_whitespace_and_comments().cloned() else {
                if let Some(position) = family_start {
                    edits.push((position, position, self.fallback.clone()));
                }
                return Ok(());
            };
            if family_value && matches!(token, Token::Semicolon | Token::Delim('!')) {
                if let Some(position) = family_start.take() {
                    edits.push((position, position, self.fallback.clone()));
                }
                family_value = false;
            }
            if family_value && !matches!(token, Token::WhiteSpace(_) | Token::Comment(_)) {
                family_start = Some(css.position().byte_index());
            }

            let url = match token {
                Token::AtKeyword(ref at) if at.eq_ignore_ascii_case("import") => {
                    let url = css.expect_url_or_string()?.to_string();
                    let conditions = css.parse_until_after(Delimiter::Semicolon, |p| {
                        let start = p.position();
                        while p.next_including_whitespace_and_comments().is_ok() {}
                        Ok(p.slice_from(start).trim().to_owned())
                    })?;
                    let value = self
                        .import(referrer, &url, &conditions)
                        .map_err(ParseError::custom)?;
                    edits.push((start, css.position().byte_index(), value));
                    None
                }
                Token::AtKeyword(ref at) => {
                    font_face = at.eq_ignore_ascii_case("font-face");
                    None
                }
                Token::Ident(ref name)
                    if add_fallback
                        && !self.fallback.is_empty()
                        && name.eq_ignore_ascii_case("font-family")
                        && css.try_parse(|p| p.expect_colon()).is_ok() =>
                {
                    let state = css.state();
                    let single_keyword = css.expect_ident_cloned().ok().is_some_and(|value| {
                        [
                            "inherit",
                            "initial",
                            "unset",
                            "revert",
                            "revert-layer",
                            "caption",
                            "icon",
                            "menu",
                            "message-box",
                            "small-caption",
                            "status-bar",
                        ]
                        .iter()
                        .any(|keyword| value.eq_ignore_ascii_case(keyword))
                    });
                    css.reset(&state);
                    family_value = !single_keyword;
                    None
                }
                Token::UnquotedUrl(url) => Some(url.to_string()),
                Token::Function(ref name) if name.eq_ignore_ascii_case("url") => {
                    Some(css.parse_nested_block(|p| Ok(p.expect_string_cloned()?.to_string()))?)
                }
                Token::BadUrl(_) => {
                    return Err(ParseError::custom(resource_error(
                        referrer,
                        css.slice_from(token_start),
                        "invalid URL",
                    )));
                }
                Token::CurlyBracketBlock
                | Token::SquareBracketBlock
                | Token::ParenthesisBlock
                | Token::Function(_) => {
                    let declarations = matches!(token, Token::CurlyBracketBlock) && !font_face;
                    css.parse_nested_block(|p| self.css_tokens(p, referrer, edits, declarations))?;
                    font_face = false;
                    if family_value {
                        family_start = Some(css.position().byte_index());
                    }
                    None
                }
                _ => None,
            };
            if let Some(url) = url {
                let staged = self
                    .stage(referrer, &url, Kind::Asset)
                    .map_err(ParseError::custom)?;
                if staged != url {
                    let mut quoted = String::new();
                    cssparser::serialize_string(&staged, &mut quoted).expect("writing to a string");
                    edits.push((start, css.position().byte_index(), format!("url({quoted})")));
                }
            }
        }
    }

    fn html_node(&mut self, node: &Handle, referrer: &str) -> Result<bool, RenderError> {
        let mut changed = false;
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let mut attrs = attrs.borrow_mut();
            let tag = name.local.as_ref();
            let mut stylesheet = false;
            if tag == "link"
                && let Some(rel) = attrs.iter_mut().find(|attr| &*attr.name.local == "rel")
                && rel
                    .value
                    .split_ascii_whitespace()
                    .any(|token| token.eq_ignore_ascii_case("stylesheet"))
            {
                // The print backend recognizes only this exact relation.
                changed |= &*rel.value != "stylesheet";
                rel.value = "stylesheet".into();
                stylesheet = true;
            }
            for attr in attrs.iter_mut() {
                let key = attr.name.local.as_ref();
                let kind = match (tag, key) {
                    ("link", "href") if stylesheet => Some(Kind::Css),
                    ("img", "src") | ("image" | "feImage" | "use", "href") => Some(Kind::Asset),
                    _ => None,
                };
                let replacement = if let Some(kind) = kind {
                    self.stage(referrer, &attr.value, kind)?
                } else if key == "style"
                    || (name.ns == ns!(svg)
                        && attr.name.ns == ns!()
                        && matches!(
                            key,
                            "clip-path"
                                | "color-profile"
                                | "cursor"
                                | "fill"
                                | "filter"
                                | "marker"
                                | "marker-start"
                                | "marker-mid"
                                | "marker-end"
                                | "mask"
                                | "stroke"
                        ))
                {
                    self.css(&attr.value, referrer, key == "style")?
                } else {
                    continue;
                };
                changed |= replacement != &*attr.value;
                attr.value = replacement.into();
            }
            if tag == "style" {
                for child in node.children.borrow().iter() {
                    if let NodeData::Text { contents } = &child.data {
                        let mut text = contents.borrow_mut();
                        let replacement = self.css(&text, referrer, false)?;
                        changed |= replacement != &**text;
                        *text = replacement.into();
                    }
                }
            }
        }
        for child in node.children.borrow().iter() {
            changed |= self.html_node(child, referrer)?;
        }
        Ok(changed)
    }
}

fn decode_data(referrer: &str, url: &str) -> Result<Vec<u8>, RenderError> {
    let invalid = || resource_error(referrer, url, "invalid data URL");
    data_url::DataUrl::process(url)
        .map_err(|_| invalid())?
        .decode_to_vec()
        .map(|(bytes, _)| bytes)
        .map_err(|_| invalid())
}

fn with_fragment(name: &str, url: &str) -> String {
    match url.split_once('#') {
        Some((_, fragment)) => format!("{name}#{fragment}"),
        None => name.into(),
    }
}

fn element_node(node: &Handle, tag: &str) -> Option<Handle> {
    if matches!(&node.data, NodeData::Element { name, .. } if &*name.local == tag) {
        return Some(node.clone());
    }
    node.children
        .borrow()
        .iter()
        .find_map(|child| element_node(child, tag))
}

pub(super) fn prepare(input: PrintInput) -> Result<Prepared, RenderError> {
    check_path(&input.document_path)?;
    for sheet in &input.stylesheets {
        check_path(&sheet.path)?;
    }
    for file in &input.settings.fallback_fonts {
        check_path(file)?;
    }
    if !input.asset_root.is_absolute() {
        return Err(RenderError::InvalidAssetRoot);
    }
    let root = input
        .asset_root
        .canonicalize()
        .ok()
        .filter(|root| root.is_dir())
        .ok_or(RenderError::InvalidAssetRoot)?;
    let mut staging = Staging {
        root,
        directory: tempfile::tempdir()?,
        staged: HashMap::new(),
        font_names: HashMap::new(),
        active: HashSet::new(),
        next_file: 0,
        svg_depth: 0,
        fallback: String::new(),
    };
    let mut font_css = String::new();
    for (index, logical) in input.settings.fallback_fonts.iter().enumerate() {
        let escaped = logical
            .replace('%', "%25")
            .replace('#', "%23")
            .replace('?', "%3F");
        let name = staging.stage(&input.document_path, &format!("/{escaped}"), Kind::Font)?;
        let family = format!("scriptorium-fallback-{index}");
        font_css.push_str(&format!(
            "@font-face {{ font-family: {family}; src: url(\"{name}\"); }}"
        ));
        staging.fallback.push_str(&format!(", {family}"));
    }
    if !staging.fallback.is_empty() {
        font_css.push_str(&format!(
            "html {{ font-family: serif{}; }}",
            staging.fallback
        ));
    }

    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(input.html);
    staging.html_node(&dom.document, &input.document_path)?;
    // Append after the body's author styles as well as those in the head.
    let target = element_node(&dom.document, "body").unwrap_or_else(|| dom.document.clone());
    for sheet in input.stylesheets {
        let css = staging.css(&sheet.css, &sheet.path, false)?;
        let name = staging.write(css.as_bytes(), "css")?;
        target
            .children
            .borrow_mut()
            .push(Node::new(NodeData::Element {
                name: QualName::new(None, ns!(html), local_name!("link")),
                attrs: RefCell::new(vec![
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("rel")),
                        value: "stylesheet".into(),
                    },
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("href")),
                        value: name.into(),
                    },
                ]),
                template_contents: RefCell::new(None),
                mathml_annotation_xml_integration_point: false,
            }));
    }
    let mut bytes = Vec::new();
    html5ever::serialize(
        &mut bytes,
        &SerializableHandle::from(dom.document.clone()),
        Default::default(),
    )?;
    Ok(Prepared {
        html: String::from_utf8(bytes).expect("HTML serializer emits UTF-8"),
        directory: staging.directory,
        document_path: input.document_path,
        font_css,
    })
}
