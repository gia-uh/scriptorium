//! Static editions built from the same compiled blocks as print.
use crate::{Block, Counters, Publication, Result, escape, html, theme};
use serde_json::{Value as Json, json};
use serde_yaml::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

pub type Files = BTreeMap<String, Vec<u8>>;

pub struct Site {
    pub files: Files,
    pub version: Option<String>,
}

impl Site {
    pub fn write(&self, root: &Path) -> Result<()> {
        for name in self.files.keys() {
            if Path::new(name)
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(format!("invalid edition path {name:?}").into());
            }
            for parent in Path::new(name)
                .ancestors()
                .filter(|path| !path.as_os_str().is_empty())
            {
                if root.join(parent).is_symlink() {
                    return Err(format!("edition path uses a symbolic link: {parent:?}").into());
                }
            }
        }
        let ordinary = self
            .files
            .iter()
            .filter(|(name, _)| name.as_str() != "sw.js");
        let worker = self.files.get_key_value("sw.js");
        for (name, bytes) in ordinary.chain(worker) {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, bytes)?;
        }
        Ok(())
    }
}

fn packaged(path: &str) -> &'static str {
    theme::browser_resource(path)
}

fn meta<'a>(publication: &'a Publication, key: &str) -> &'a str {
    publication
        .metadata
        .get(key)
        .or_else(|| publication.theme.metadata.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn section(counters: Counters, classes: &str, body: &str) -> String {
    format!(
        "<section class=\"{classes}\" style=\"counter-reset: chapter {} part {} figure {} audio {}\">{body}</section>",
        counters.chapter, counters.part, counters.figure, counters.audio
    )
}

fn chunks(blocks: &[Block], level: u8) -> Vec<&[Block]> {
    let mut starts = vec![0];
    for (index, block) in blocks.iter().enumerate() {
        if block
            .heading
            .as_ref()
            .is_some_and(|heading| heading.level == level)
        {
            let opener = index.checked_sub(1).filter(|previous| {
                let previous = &blocks[*previous];
                previous.master.is_some()
                    || previous
                        .html
                        .trim_start()
                        .starts_with("<figure class=\"fullpage")
            });
            let start = opener.unwrap_or(index);
            if start != *starts.last().unwrap() {
                starts.push(start);
            }
        }
    }
    starts.push(blocks.len());
    starts
        .windows(2)
        .map(|indices| &blocks[indices[0]..indices[1]])
        .collect()
}

fn visible(block: &Block) -> bool {
    !block.html.trim().is_empty()
}

fn attributes(
    fragment: &str,
    mut transform: impl FnMut(&[u8], &[u8], &str) -> Option<String>,
) -> String {
    let mut replacements = Vec::new();
    for tag in html::start_tags(fragment) {
        for (key, value) in tag.attributes {
            if let Some(new_value) = transform(&tag.name, &key, html::text(&value)) {
                let start = value.span.start;
                let rest = fragment[start + key.len()..].trim_start();
                let Some(rest) = rest.strip_prefix('=') else {
                    continue;
                };
                let rest = rest.trim_start();
                let value_start = fragment.len() - rest.len();
                let end = match rest.as_bytes().first() {
                    Some(quote @ (b'\'' | b'"')) => {
                        2 + rest[1..].find(char::from(*quote)).unwrap_or_default()
                    }
                    _ => rest
                        .find(|c: char| c.is_ascii_whitespace() || c == '>')
                        .unwrap_or(rest.len()),
                };
                replacements.push((
                    value_start,
                    value_start + end,
                    format!("\"{}\"", escape(&new_value)),
                ));
            }
        }
    }
    replacements.sort_unstable_by_key(|&(start, _, _)| start);
    let mut output = fragment.to_owned();
    for (start, end, value) in replacements.into_iter().rev() {
        output.replace_range(start..end, &value);
    }
    output
}

fn text(fragment: &str) -> String {
    html::tokens(fragment)
        .filter_map(|token| match token {
            html5gum::Token::String(value) => Some(html::text(&value).to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone, Copy)]
struct Images {
    max_width: u32,
    quality: f32,
    lazy: bool,
}

impl Images {
    fn new(spec: &Value, reader: bool) -> Result<Self> {
        let max_width = spec["image-max-width"].as_u64().unwrap_or(1600);
        let quality = spec["image-quality"].as_u64().unwrap_or(80);
        if !(1..=u32::MAX as u64).contains(&max_width) || quality > 100 {
            return Err("invalid web image dimensions or quality".into());
        }
        Ok(Self {
            max_width: max_width as u32,
            quality: quality as f32,
            lazy: reader && spec["offline-images"].as_bool() == Some(false),
        })
    }
}

fn asset(
    publication: &Publication,
    url: &str,
    directory: &str,
    files: &mut Files,
) -> Result<String> {
    copy_asset(&publication.input.asset_base, url, directory, None, files).map(|(url, _)| url)
}

fn copy_asset(
    base: &Path,
    url: &str,
    directory: &str,
    images: Option<Images>,
    files: &mut Files,
) -> Result<(String, Option<(u32, u32)>)> {
    let parsed = theme::file_url(base, url)?;
    if parsed.scheme() != "file" || url.starts_with("//") {
        return Ok((url.into(), None));
    }
    let source = parsed
        .to_file_path()
        .map_err(|_| format!("invalid local asset {url:?}"))?;
    let mut bytes = fs::read(&source).map_err(|error| format!("{}: {error}", source.display()))?;
    let mut extension: String = source
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("bin")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    let mut dimensions = None;
    if let Some(images) = images
        && matches!(extension.as_str(), "jpg" | "jpeg" | "png" | "gif" | "webp")
    {
        let image = decode_image(&bytes)?;
        let image = if image.width() > images.max_width {
            image.resize(
                images.max_width,
                u32::MAX,
                image::imageops::FilterType::Lanczos3,
            )
        } else {
            image
        }
        .to_rgba8();
        dimensions = Some(image.dimensions());
        bytes = encode_webp(&image, images.quality)?;
        extension = "webp".into();
    }
    let name = format!("{directory}/{}.{extension}", &digest(&bytes)[..20]);
    files.entry(name.clone()).or_insert(bytes);
    let url = format!(
        "{}{}{}",
        name,
        parsed
            .query()
            .map_or_else(String::new, |value| format!("?{value}")),
        parsed
            .fragment()
            .map_or_else(String::new, |value| format!("#{value}"))
    );
    Ok((url, dimensions))
}

fn decode_image(bytes: &[u8]) -> Result<image::DynamicImage> {
    use image::{DynamicImage, ImageBuffer};
    use std::io::Cursor;

    let image = match image::guess_format(bytes)? {
        image::ImageFormat::Png => {
            let mut decoder = png::Decoder::new(Cursor::new(bytes));
            decoder.set_transformations(png::Transformations::normalize_to_color8());
            let mut reader = decoder.read_info()?;
            let mut pixels = vec![0; reader.output_buffer_size().ok_or("PNG is too large")?];
            let frame = reader.next_frame(&mut pixels)?;
            pixels.truncate(frame.buffer_size());
            let (width, height) = (frame.width, frame.height);
            match frame.color_type {
                png::ColorType::Grayscale => {
                    ImageBuffer::from_raw(width, height, pixels).map(DynamicImage::ImageLuma8)
                }
                png::ColorType::GrayscaleAlpha => {
                    ImageBuffer::from_raw(width, height, pixels).map(DynamicImage::ImageLumaA8)
                }
                png::ColorType::Rgb => {
                    ImageBuffer::from_raw(width, height, pixels).map(DynamicImage::ImageRgb8)
                }
                png::ColorType::Rgba => {
                    ImageBuffer::from_raw(width, height, pixels).map(DynamicImage::ImageRgba8)
                }
                png::ColorType::Indexed => None,
            }
        }
        image::ImageFormat::Jpeg => {
            let options = zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::RGB);
            let mut decoder = zune_jpeg::JpegDecoder::new_with_options(
                zune_core::bytestream::ZCursor::new(bytes),
                options,
            );
            let pixels = decoder
                .decode()
                .map_err(|error| format!("JPEG decoding failed: {error:?}"))?;
            let info = decoder.info().ok_or("missing JPEG dimensions")?;
            ImageBuffer::from_raw(info.width.into(), info.height.into(), pixels)
                .map(DynamicImage::ImageRgb8)
        }
        _ => return Ok(image::load_from_memory(bytes)?),
    };
    image.ok_or_else(|| "invalid decoded image dimensions or color format".into())
}

fn encode_webp(image: &image::RgbaImage, quality: f32) -> Result<Vec<u8>> {
    let width = i32::try_from(image.width())?;
    let height = i32::try_from(image.height())?;
    let stride = width.checked_mul(4).ok_or("image row is too wide")?;
    let mut buffer = std::ptr::null_mut();
    // ImageBuffer owns width * height tightly packed RGBA pixels. The encoder
    // writes a separate allocation and accepts a pointer for that allocation.
    let length = unsafe {
        libwebp_sys::WebPEncodeRGBA(image.as_ptr(), width, height, stride, quality, &mut buffer)
    };
    if buffer.is_null() || length == 0 {
        return Err("WebP encoding failed".into());
    }
    // Success transfers the allocation to the caller. Copy exactly the
    // returned length and release it with the codec's matching allocator.
    let encoded = unsafe {
        let bytes = std::slice::from_raw_parts(buffer, length).to_vec();
        libwebp_sys::WebPFree(buffer.cast());
        bytes
    };
    Ok(encoded)
}

fn body(
    publication: &Publication,
    blocks: &[Block],
    files: &mut Files,
    reader: bool,
    images: Images,
) -> Result<String> {
    let mut body = String::new();
    let mut first_paragraph = true;
    for (index, block) in blocks.iter().enumerate() {
        if block.page_break && reader && index != 0 && index + 1 != blocks.len() {
            body.push_str("<div class=\"pagebreak\"></div>");
        }
        if !visible(block) {
            continue;
        }
        let mut failure = None;
        let mut sizes = Vec::new();
        let mut fragment = attributes(&block.html, |tag, key, value| {
            if !html::asset_attribute(tag, key) || value.starts_with('#') {
                return None;
            }
            let directory = if matches!(tag, b"audio" | b"video" | b"source") {
                "media"
            } else {
                "img"
            };
            let images = (tag == b"img").then_some(images);
            match copy_asset(
                &publication.input.asset_base,
                value,
                directory,
                images,
                files,
            ) {
                Ok((url, dimensions)) => {
                    if tag == b"img" {
                        sizes.push(dimensions);
                    }
                    Some(url)
                }
                Err(error) => {
                    failure = Some(error);
                    None
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        let mut sizes = sizes.into_iter();
        let mut image_attributes = Vec::new();
        for position in html::tag_starts(&fragment, b"img") {
            let tag = html::start_tags(&fragment[position..]).next().unwrap();
            let mut attrs = String::new();
            if images.lazy && html::attr(&tag, b"loading").is_none() {
                attrs.push_str(" loading=\"lazy\"");
            }
            if html::attr(&tag, b"src").is_some_and(|src| !src.starts_with('#'))
                && let Some(Some((width, height))) = sizes.next()
                && reader
                && html::attr(&tag, b"width").is_none()
                && html::attr(&tag, b"height").is_none()
            {
                attrs.push_str(&format!(" width=\"{width}\" height=\"{height}\""));
            }
            image_attributes.push((position, attrs));
        }
        for (position, attrs) in image_attributes.into_iter().rev() {
            fragment.insert_str(position + "<img".len(), &attrs);
        }
        if reader && first_paragraph && fragment.starts_with("<p>") {
            first_paragraph = false;
            if fragment[3..].starts_with(char::is_alphabetic) {
                fragment.replace_range(..3, "<p class=\"dropcap\">");
            }
        }
        let class = if block.master.is_some() {
            "fullpage"
        } else if block.keep {
            "unit keep"
        } else {
            "unit"
        };
        body.push_str(&format!(
            "<div class=\"{class}\"{}>{fragment}</div>",
            block.source_attribute()
        ));
    }
    Ok(body)
}

fn counters_after(publication: &Publication, index: usize, previous: Counters) -> Counters {
    let mut last = previous;
    for target in publication
        .targets
        .values()
        .filter(|target| target.block <= index)
    {
        last.chapter = last.chapter.max(target.counters.chapter);
        last.part = last.part.max(target.counters.part);
        last.figure = last.figure.max(target.counters.figure);
        last.audio = last.audio.max(target.counters.audio);
    }
    last
}

fn script_tags(publication: &Publication, spec: &Value, files: &mut Files) -> Result<String> {
    let mut scripts = String::new();
    for value in spec["js"].as_sequence().into_iter().flatten() {
        let path = value.as_str().ok_or("js must contain paths")?;
        files.insert(
            path.into(),
            fs::read(publication.input.asset_base.join(path))?,
        );
        scripts.push_str(&format!("<script src=\"{}\" defer></script>", escape(path)));
    }
    Ok(scripts)
}

fn stylesheet(css: &str, base: &Path, files: &mut Files) -> Result<String> {
    theme::rewrite_urls(css, |url| {
        if theme::external(url) && !url.starts_with("file:") {
            return Ok(None);
        }
        let is_font = matches!(
            theme::mime(url.split(['?', '#']).next().unwrap_or(url)),
            "font/woff" | "font/woff2" | "font/ttf" | "font/otf"
        );
        copy_asset(
            base,
            url,
            if is_font { "fonts" } else { "img" },
            None,
            files,
        )
        .map(|(url, _)| Some(url))
    })
}

fn styles(
    publication: &Publication,
    spec: &Value,
    layout: &str,
    files: &mut Files,
) -> Result<String> {
    let root = &publication.input.asset_base;
    let mut css = stylesheet(&publication.theme.css, root, files)?;
    css.push_str("\n@media screen{.audio-print{display:none}}\n");
    css.push_str(packaged(layout));
    for value in spec["css"].as_sequence().into_iter().flatten() {
        let path = root.join(value.as_str().ok_or("css must contain paths")?);
        css.push('\n');
        css.push_str(&stylesheet(
            &fs::read_to_string(&path)?,
            path.parent().unwrap(),
            files,
        )?);
    }
    Ok(css)
}

pub fn build(publication: &Publication, spec: &Value, reader: bool, files: Files) -> Result<Site> {
    let mut files = files;
    let version = if reader {
        Some(book(publication, spec, &mut files)?)
    } else {
        docs(publication, spec, &mut files)?
    };
    Ok(Site { files, version })
}

fn book(publication: &Publication, spec: &Value, files: &mut Files) -> Result<String> {
    const EN: &str = r#"{"contents":"Contents","reading":"Reading","size":"Size","mode":"Mode","light":"Light","sepia":"Sepia","dark":"Night","install":"Install","go_to_page":"Go to page","offline":"✓ offline","ios_hint":"On an iPhone or iPad, use Share, then Add to Home Screen.","update":"A new edition of this book is available.","update_button":"Update"}"#;
    const ES: &str = r#"{"contents":"Índice","reading":"Lectura","size":"Letra","mode":"Tema","light":"Claro","sepia":"Sepia","dark":"Noche","install":"Instalar","go_to_page":"Ir a página","offline":"✓ sin conexión","ios_hint":"En iPhone o iPad, toca Compartir y luego Añadir a pantalla de inicio.","update":"Hay una edición nueva de este libro.","update_button":"Actualizar"}"#;
    let title = meta(publication, "title");
    let subtitle = meta(publication, "subtitle");
    let lang = meta(publication, "lang");
    let lang = if lang.is_empty() { "en" } else { lang };
    let strings: Json = serde_json::from_str(if lang == "es" { ES } else { EN })?;
    let images = Images::new(spec, true)?;
    let mut front = String::new();
    if let Some(cover) = spec["cover"].as_str() {
        let (cover, _) = copy_asset(
            &publication.input.asset_base,
            cover,
            "img",
            Some(images),
            files,
        )?;
        front.push_str(&format!(
            "<div class=\"fullpage cover\"><img src=\"{}\" alt=\"{}\"></div>",
            escape(&cover),
            escape(title)
        ));
    }
    front.push_str(&format!("<section class=\"titlepage\"><p class=\"book-title\">{}</p><p class=\"book-subtitle\">{}</p><p class=\"book-author\">{}</p></section>", escape(title), escape(subtitle), escape(meta(publication, "author"))));
    let mut sections = vec![section(Counters::default(), "chapter front", &front)];
    let mut toc = Vec::new();
    let mut counters = Counters::default();
    let mut position = 0;
    let level = if publication.blocks.iter().any(|block| {
        block
            .heading
            .as_ref()
            .is_some_and(|heading| heading.level == 1)
    }) {
        1
    } else {
        2
    };
    for block_group in chunks(&publication.blocks, level) {
        position += block_group.len();
        if !block_group.iter().any(visible) {
            continue;
        }
        let index = sections.len();
        let heading = block_group
            .iter()
            .filter_map(|block| block.heading.as_ref())
            .find(|heading| heading.level == level);
        if let Some(heading) =
            heading.filter(|heading| !heading.classes.iter().any(|class| class == "unlisted"))
        {
            toc.push(json!({"id": heading.id, "title": heading.label, "chapter": index, "part": heading.classes.iter().any(|class| class == "part")}));
        }
        let class = if heading.is_some() {
            "chapter recto"
        } else {
            "chapter"
        };
        sections.push(section(
            counters,
            class,
            &body(publication, block_group, files, true, images)?,
        ));
        counters = counters_after(publication, position.saturating_sub(1), counters);
    }
    let mut chapters = Vec::new();
    let mut ids = BTreeMap::new();
    let edition = digest(sections.concat().as_bytes());
    for (index, html) in sections.into_iter().enumerate() {
        for tag in html::start_tags(&html) {
            if let Some(id) = html::attr(&tag, b"id") {
                ids.entry(id.to_owned()).or_insert(index);
            }
        }
        let path = format!("chapters/{index:03}.html");
        chapters.push(json!({"file": path, "chars": text(&html).chars().count()}));
        files.insert(path, html.into_bytes());
    }
    let config =
        json!({"toc":toc,"ids":ids,"strings":strings,"chapters":chapters,"edition":&edition[..12]});
    let scripts = script_tags(publication, spec, files)?;
    let shell = packaged("base/reader/index.html");
    let values = [
        ("lang", escape(lang)),
        ("title", escape(title)),
        ("subtitle", escape(subtitle)),
        ("book", config.to_string().replace("</", "<\\/")),
        ("scripts", format!("<script>addEventListener('hashchange',()=>location.reload())</script>{scripts}")),
        (
            "head",
            "<link rel=\"manifest\" href=\"manifest.webmanifest\"><link rel=\"icon\" href=\"icons/icon-192.png\"><link rel=\"apple-touch-icon\" href=\"icons/icon-192.png\">".into(),
        ),
    ];
    let substitutions = regex::Regex::new(r"\{\{([\w.]+)\}\}").unwrap();
    let shell = substitutions.replace_all(shell, |matched: &regex::Captures| {
        if let Some(key) = matched[1].strip_prefix("s.") {
            escape(strings[key].as_str().unwrap_or_default())
        } else {
            values
                .iter()
                .find(|(key, _)| *key == &matched[1])
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        }
    });
    files.insert("index.html".into(), shell.into_owned().into_bytes());
    let css = styles(publication, spec, "base/reader/reader.css", files)?;
    let sizes = regex::Regex::new(r"(font-size\s*:\s*)([\d.]+)pt\b").unwrap();
    let css = sizes.replace_all(&css, |matched: &regex::Captures| {
        format!(
            "{}calc(var(--reader-size) * {:.5})",
            &matched[1],
            matched[2].parse::<f64>().unwrap_or(11.0) / 11.0
        )
    });
    files.insert("book.css".into(), css.into_owned().into_bytes());
    files.insert(
        "reader.js".into(),
        packaged("base/reader/reader.js").as_bytes().to_vec(),
    );
    let icons = icons(publication, spec, files)?;
    files.insert("manifest.webmanifest".into(), serde_json::to_vec(&json!({"name":title,"short_name":title,"description":subtitle,"lang":lang,"start_url":"./","scope":"./","display":"standalone","background_color":"#2b2118","theme_color":"#2b2118","icons":icons}))?);

    let mut hash = Sha256::new();
    let mut precache = vec!["./".to_owned()];
    let images = spec["offline-images"].as_bool().unwrap_or(true);
    let media = spec["offline-media"].as_bool().unwrap_or(false);
    for (path, bytes) in files.iter() {
        hash.update(path.as_bytes());
        hash.update(b"\0");
        hash.update(bytes);
        if !(path.starts_with("img/") && !images || path.starts_with("media/") && !media) {
            precache.push(
                path.split('/')
                    .map(|segment| {
                        url::form_urlencoded::byte_serialize(segment.as_bytes())
                            .collect::<String>()
                            .replace('+', "%20")
                    })
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
    let version = format!("{:x}", hash.finalize())[..12].to_owned();
    let worker = packaged("base/reader/sw.js")
        .replace("__VERSION__", &version)
        .replace("__ASSETS__", &serde_json::to_string(&precache)?)
        .replace("__LAZY_IMAGES__", if images { "false" } else { "true" })
        .replace("__PRECACHE_MEDIA__", if media { "true" } else { "false" });
    files.insert("sw.js".into(), worker.into_bytes());
    Ok(version)
}

fn icons(publication: &Publication, spec: &Value, files: &mut Files) -> Result<Vec<Json>> {
    let cover = spec["cover"]
        .as_str()
        .and_then(|url| theme::file_url(&publication.input.asset_base, url).ok())
        .and_then(|url| url.to_file_path().ok())
        .and_then(|path| fs::read(path).ok())
        .and_then(|bytes| decode_image(&bytes).ok());
    let mut icons = Vec::new();
    for (size, purpose) in [(192, "any"), (512, "any"), (512, "maskable")] {
        let path = if purpose == "maskable" {
            format!("icons/icon-maskable-{size}.png")
        } else {
            format!("icons/icon-{size}.png")
        };
        let mut icon = image::RgbaImage::from_pixel(size, size, image::Rgba([43, 33, 24, 255]));
        let area = if purpose == "maskable" {
            size * 7 / 10
        } else {
            size
        };
        if let Some(cover) = &cover {
            let cover = cover
                .resize(area, area, image::imageops::FilterType::Lanczos3)
                .to_rgba8();
            let x = i64::from((size - cover.width()) / 2);
            let y = i64::from((size - cover.height()) / 2);
            image::imageops::overlay(&mut icon, &cover, x, y);
        } else {
            for y in size / 4..size * 3 / 4 {
                for x in size / 4..size * 3 / 4 {
                    if x.abs_diff(size / 2) > size / 100 {
                        icon.put_pixel(x, y, image::Rgba([247, 235, 208, 255]));
                    }
                }
            }
        }
        let mut output = Vec::new();
        let mut encoder = png::Encoder::new(&mut output, size, size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header()?.write_image_data(icon.as_raw())?;
        files.insert(path.clone(), output);
        icons.push(json!({"src":path,"sizes":format!("{size}x{size}"),"type":"image/png","purpose":purpose}));
    }
    Ok(icons)
}

struct Page {
    slug: String,
    title: String,
    body: String,
    outline: String,
    listed: bool,
    source: Option<usize>,
    part: bool,
    route: bool,
    heading_anchor: Option<(String, String)>,
}

fn docs(publication: &Publication, spec: &Value, files: &mut Files) -> Result<Option<String>> {
    let images = Images::new(spec, false)?;
    let mut pages = Vec::new();
    let mut slugs = BTreeSet::from(["index".to_owned(), "404".to_owned()]);
    let mut counters = Counters::default();
    let mut position = 0;
    let title = meta(publication, "title");
    let lang = meta(publication, "lang");
    let lang = if lang.is_empty() { "en" } else { lang };
    let scripts = script_tags(publication, spec, files)?;
    let mut search = Vec::new();
    let mut owners = BTreeMap::new();
    let index_source = publication.input.sources.first().filter(|_| {
        matches!(
            publication
                .input
                .path
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("yaml" | "yml")
        )
    });
    let index_source = index_source.map(|source| source.occurrence);
    let groups = chunks(&publication.blocks, 1);
    for (index, group) in groups.iter().enumerate() {
        let heading_block = group.iter().find(|block| {
            block
                .heading
                .as_ref()
                .is_some_and(|heading| heading.level == 1)
        });
        let heading = heading_block.and_then(|block| block.heading.as_ref());
        if index == 0 && heading.is_some() {
            pages.push(Page {
                slug: "index".into(),
                title: title.into(),
                body: String::new(),
                outline: String::new(),
                listed: true,
                source: index_source,
                part: false,
                route: true,
                heading_anchor: None,
            });
        }
        let mut slug = "index".to_owned();
        if let Some(heading) = heading {
            // Fragment IDs can be authored verbatim. Keep URL and filesystem separators out of slugs.
            let base: String = heading
                .id
                .chars()
                .map(|value| {
                    if value.is_alphanumeric() || matches!(value, '-' | '_') {
                        value
                    } else {
                        '-'
                    }
                })
                .collect();
            slug = base.clone();
            let mut suffix = 2;
            while !slugs.insert(slug.clone()) {
                slug = format!("{base}-{suffix}");
                suffix += 1;
            }
        }
        let page_title = heading.map_or(title, |heading| heading.label.as_str());
        let part =
            heading.is_some_and(|heading| heading.classes.iter().any(|class| class == "part"));
        let route = !part
            || group.iter().any(|block| {
                visible(block)
                    && block
                        .heading
                        .as_ref()
                        .is_none_or(|heading| heading.level != 1)
            });
        let mut outline = String::new();
        let fragment = body(publication, group, files, false, images)?;
        if route {
            for tag in html::start_tags(&fragment) {
                if let Some(id) = html::attr(&tag, b"id") {
                    owners.entry(id.to_owned()).or_insert_with(|| slug.clone());
                }
            }
        }
        let fragment = heading_anchors(fragment);
        let mut starts = vec![(0, None)];
        for (offset, block) in group.iter().enumerate() {
            if let Some(heading) = block
                .heading
                .as_ref()
                .filter(|heading| matches!(heading.level, 2 | 3))
            {
                starts.push((offset, Some(heading)));
                outline.push_str(&format!(
                    "<li class=\"h{}\"><a href=\"#{}\">{}</a></li>",
                    heading.level,
                    escape(&heading.id),
                    escape(&heading.label)
                ));
            }
        }
        for (part, (offset, heading)) in starts.iter().enumerate().filter(|_| route) {
            let end = starts
                .get(part + 1)
                .map_or(group.len(), |(offset, _)| *offset);
            let excerpt = group[*offset..end]
                .iter()
                .filter(|block| block.heading.is_none())
                .map(|block| text(&block.html))
                .collect::<Vec<_>>()
                .join(" ");
            if !excerpt.trim().is_empty() || heading.is_some() {
                let suffix = heading.map_or_else(String::new, |heading| format!("#{}", heading.id));
                search.push(json!({"page":page_title,"title":heading.map_or(page_title, |heading| heading.label.as_str()),"url":format!("{slug}.html{suffix}"),"text":excerpt.chars().take(600).collect::<String>()}));
            }
        }
        pages.push(Page {
            slug,
            title: page_title.into(),
            source: if heading.is_none() && index_source.is_some() {
                index_source
            } else {
                group
                    .iter()
                    .find(|block| block.heading.is_some())
                    .and_then(|block| block.origin.as_ref())
                    .map(|origin| origin.occurrence)
            },
            body: section(counters, "chapter", &fragment),
            outline,
            part,
            route,
            heading_anchor: heading
                .zip(heading_block)
                .map(|(heading, block)| (heading.id.clone(), block.source_attribute())),
            listed: !heading
                .is_some_and(|heading| heading.classes.iter().any(|class| class == "unlisted")),
        });
        position += group.len();
        counters = counters_after(publication, position.saturating_sub(1), counters);
    }
    let scheme = spec["palette"]["scheme"].as_str().unwrap_or("auto");
    let mut body_classes = String::from("docs");
    if spec["typography"].as_str() != Some("theme") {
        body_classes.push_str(" typo-docs");
    }
    if spec["palette"]["primary"].as_str().is_some() {
        body_classes.push_str(" has-primary");
    }
    let logo = spec["logo"]
        .as_str()
        .map(|path| asset(publication, path, "img", files))
        .transpose()?;
    let favicon = spec["favicon"]
        .as_str()
        .map(|path| asset(publication, path, "img", files))
        .transpose()?;
    let logo = logo.map_or_else(String::new, |path| {
        format!("<img class=\"logo\" src=\"{}\" alt=\"\">", escape(&path))
    });
    let icon = favicon.map_or_else(String::new, |path| {
        format!("<link rel=\"icon\" href=\"{}\">", escape(&path))
    });
    let version = docs_version(spec, &publication.input.asset_base);
    let repo = spec["repo-url"]
        .as_str()
        .map_or_else(String::new, repo_widget);
    // A heading-only part is a navigation label. Retain its fragment on the
    // next route so inbound links to it still land at the right boundary.
    for index in 0..pages.len() {
        if pages[index].route {
            continue;
        }
        if let Some((id, marker)) = pages[index].heading_anchor.take() {
            let neighbor = pages[index + 1..]
                .iter()
                .position(|page| page.route)
                .map_or_else(
                    || pages[..index].iter().rposition(|page| page.route),
                    |offset| Some(index + 1 + offset),
                );
            if let Some(neighbor) = neighbor {
                let page = &mut pages[neighbor];
                owners.insert(id.clone(), page.slug.clone());
                page.body
                    .insert_str(0, &format!("<span id=\"{}\"{marker}></span>", escape(&id)));
            }
        }
    }
    let routes: Vec<_> = pages.iter().filter(|page| page.route).collect();
    for (index, page) in routes.iter().enumerate() {
        let navigation = docs_navigation(&pages, &page.slug);
        let local: BTreeSet<_> = html::start_tags(&page.body)
            .filter_map(|tag| html::attr(&tag, b"id").map(str::to_owned))
            .collect();
        let mut body = attributes(&page.body, |tag, key, value| {
            if tag != b"a" || key != b"href" {
                return None;
            }
            let id = value.strip_prefix('#')?;
            let owner = owners.get(id)?;
            (owner != &page.slug && !local.contains(id)).then(|| format!("{owner}.html{value}"))
        });
        if page.slug == "index" && !title.is_empty() {
            body.insert_str(
                0,
                &format!("<h1 class=\"unnumbered docs-title\">{}</h1>", escape(title)),
            );
            body.push_str(&format!(
                "<nav class=\"contents\"><ul>{navigation}</ul></nav>"
            ));
        }
        let mut pager = String::new();
        for (relation, other) in [
            ("prev", index.checked_sub(1).and_then(|i| routes.get(i))),
            ("next", routes.get(index + 1)),
        ] {
            if let Some(other) = other {
                pager.push_str(&format!(
                    "<a rel=\"{relation}\" href=\"{}.html\">{}</a>",
                    escape(&other.slug),
                    escape(&other.title)
                ));
            }
        }
        let outline = if page.outline.is_empty() {
            String::new()
        } else {
            format!(
                "<aside class=\"outline\"><p>On this page</p><ul>{}</ul></aside>",
                page.outline
            )
        };
        let page_title = escape(&page.title);
        let title = escape(title);
        let footer = escape(spec["footer"].as_str().unwrap_or(""));
        let version = escape(&version);
        let date = page
            .source
            .and_then(|source| {
                let path = source_path(publication, source)?;
                git(
                    &publication.input.asset_base,
                    &["log", "-1", "--format=%cs", "--", &path],
                )
                .filter(|date| !date.is_empty())
                .map(|date| format!("<span>Last updated {}</span>", escape(&date)))
            })
            .unwrap_or_default();
        let edit = page
            .source
            .and_then(|source| edit_link(publication, spec, source))
            .map_or_else(String::new, |url| {
                format!(
                    "<a class=\"edit\" href=\"{}\">Edit this page</a>",
                    escape(&url)
                )
            });
        let head = if let Some(base) = publication
            .metadata
            .get("base-url")
            .and_then(Value::as_str)
            .filter(|base| !base.is_empty())
        {
            let base = format!("{}/", base.trim_end_matches('/'));
            let relative = if page.slug == "index" {
                String::new()
            } else {
                format!("{}.html", page.slug)
            };
            let url = url::Url::parse(&base)?.join(&relative)?;
            let url = escape(url.as_str());
            format!(
                "<link rel=\"canonical\" href=\"{url}\"><meta property=\"og:url\" content=\"{url}\">"
            )
        } else {
            String::new()
        };
        let document = format!(
            r#"<!doctype html>
<html lang="{}" data-scheme-default="{}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{page_title}</title><meta property="og:title" content="{page_title}"><meta property="og:type" content="website">{head}{icon}<link rel="stylesheet" href="docs.css">
<script>(()=>{{const d=document.documentElement;let mode=d.dataset.schemeDefault;try{{mode=localStorage.getItem('scriptorium-scheme')||mode}}catch{{}}d.dataset.schemeMode=mode;d.dataset.scheme=mode==='auto'?(matchMedia('(prefers-color-scheme:dark)').matches?'dark':'light'):mode}})()</script>
<script src="docs.js" defer></script>{scripts}</head>
<body class="{body_classes}" data-copy="Copy" data-copied="Copied" style="--docs-output-label: 'Output'">
<header class="topbar"><button class="menu" type="button" aria-label="Menu" aria-expanded="false">☰</button>
<a class="site-title" href="index.html">{logo}<span>{title}</span></a><span class="version">{version}</span>
<div class="search"><input type="search" placeholder="Search" aria-label="Search" autocomplete="off"><div class="search-results" data-none="No results" hidden></div></div>
<button class="scheme" type="button" aria-label="Color scheme"></button>{repo}</header>
<div class="layout"><nav class="sidebar" aria-label="Contents"><ul>{navigation}</ul></nav>
<main>{body}<footer class="page-foot"><span>{date} {edit}</span><span class="site-footer">{footer}</span></footer><nav class="pager">{pager}</nav></main>{outline}</div>
</body></html>"#,
            escape(lang),
            escape(scheme)
        );
        files.insert(format!("{}.html", page.slug), document.into_bytes());
    }
    let mut css = styles(publication, spec, "base/docs/docs.css", files)?;
    let mut palette = String::new();
    for (field, property) in [("primary", "--docs-primary"), ("accent", "--docs-accent")] {
        if let Some(color) = spec["palette"][field].as_str() {
            if color.contains(['{', '}', ';', '<', '>']) {
                return Err(format!("invalid palette color {color:?}").into());
            }
            palette.push_str(&format!("{property}:{color};"));
            if field == "accent" {
                palette.push_str(&format!("--accent:{color};"));
            }
        }
    }
    css.push_str(&format!(":root,:root[data-scheme=dark]{{{palette}}}"));
    files.insert("docs.css".into(), css.into_bytes());
    files.insert(
        "docs.js".into(),
        packaged("base/docs/docs.js").as_bytes().to_vec(),
    );
    files.insert("search.json".into(), serde_json::to_vec(&search)?);
    let base = meta(publication, "base-url");
    let base_tag = if base.is_empty() {
        String::new()
    } else {
        format!("<base href=\"{}/\">", escape(base.trim_end_matches('/')))
    };
    files.insert("404.html".into(), format!("<!doctype html><meta charset=\"utf-8\">{base_tag}<title>Page not found</title><h1>Page not found</h1><a href=\"index.html\">Contents</a>").into_bytes());
    if !base.is_empty() {
        let root = url::Url::parse(&format!("{}/", base.trim_end_matches('/')))?;
        let mut sitemap = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">",
        );
        for page in routes {
            sitemap.push_str(&format!(
                "<url><loc>{}</loc></url>",
                escape(root.join(&format!("{}.html", page.slug))?.as_str())
            ));
        }
        sitemap.push_str("</urlset>");
        files.insert("sitemap.xml".into(), sitemap.into_bytes());
    }
    Ok((!version.is_empty()).then_some(version))
}

fn heading_anchors(mut fragment: String) -> String {
    let mut current = None;
    let mut anchors = Vec::new();
    for token in html::tokens(&fragment) {
        match token {
            html5gum::Token::StartTag(tag) if matches!(tag.name.as_slice(), b"h2" | b"h3") => {
                current = html::attr(&tag, b"id").map(str::to_owned);
            }
            html5gum::Token::EndTag(tag) if matches!(tag.name.as_slice(), b"h2" | b"h3") => {
                if let Some(id) = current.take() {
                    anchors.push((tag.span.start, id));
                }
            }
            _ => {}
        }
    }
    for (at, id) in anchors.into_iter().rev() {
        fragment.insert_str(
            at,
            &format!(
                "<a class=\"anchor\" aria-label=\"Permalink\" href=\"#{}\">#</a>",
                escape(&id)
            ),
        );
    }
    fragment
}

fn docs_navigation(pages: &[Page], current: &str) -> String {
    let mut navigation = String::new();
    let mut group = false;
    for page in pages
        .iter()
        .filter(|page| page.listed && page.slug != "index")
    {
        let active = if page.slug == current {
            " aria-current=\"page\""
        } else {
            ""
        };
        let title = escape(&page.title);
        let slug = escape(&page.slug);
        if page.part {
            if group {
                navigation.push_str("</ul></li>");
            }
            group = true;
            if page.route {
                navigation.push_str(&format!("<li class=\"part-group\"><a class=\"part\" href=\"{slug}.html\"{active}>{title}</a><ul>"));
            } else {
                navigation.push_str(&format!(
                    "<li class=\"part-group\"><span class=\"part\">{title}</span><ul>"
                ));
            }
        } else {
            navigation.push_str(&format!(
                "<li><a href=\"{slug}.html\"{active}>{title}</a></li>"
            ));
        }
    }
    if group {
        navigation.push_str("</ul></li>");
    }
    navigation
}

fn git(base: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(base)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn docs_version(spec: &Value, base: &Path) -> String {
    match spec["version"].as_str() {
        Some("auto") => {
            let regex = regex::Regex::new(r#"(?m)^version\s*=\s*["']([^"']+)["']"#).unwrap();
            for directory in base.ancestors() {
                if let Ok(config) = fs::read_to_string(directory.join("pyproject.toml"))
                    && let Some(version) = regex.captures(&config)
                {
                    return version[1].to_owned();
                }
            }
            git(base, &["describe", "--tags"]).unwrap_or_default()
        }
        Some(value) => value.into(),
        None => String::new(),
    }
}

fn source_path(publication: &Publication, source: usize) -> Option<String> {
    let path = publication.input.sources[source]
        .path
        .strip_prefix(&publication.input.asset_base)
        .ok()?;
    Some(path.to_str()?.replace(std::path::MAIN_SEPARATOR, "/"))
}

fn repository(url: &url::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mut parts = url.path_segments()?;
    let owner = parts.next().filter(|part| !part.is_empty())?;
    let name = parts.next().filter(|part| !part.is_empty())?;
    Some(format!(
        "{owner}/{}",
        name.strip_suffix(".git").unwrap_or(name)
    ))
}

fn repo_widget(address: &str) -> String {
    let Ok(repo) = url::Url::parse(address) else {
        return String::new();
    };
    if !matches!(repo.scheme(), "http" | "https") {
        return String::new();
    }
    let slug = repository(&repo);
    let api = match (repo.host_str(), slug.as_deref()) {
        (Some("github.com" | "www.github.com"), Some(slug)) => {
            format!(" data-github=\"{}\"", escape(slug))
        }
        _ => String::new(),
    };
    let label = escape(slug.as_deref().unwrap_or(address));
    format!(
        "<a class=\"source repo\" href=\"{}\" title=\"Source\"{api}><span class=\"repo-name\">{label}<small class=\"repo-facts\" hidden></small></span></a>",
        escape(address)
    )
}

fn edit_link(publication: &Publication, spec: &Value, source: usize) -> Option<String> {
    let repo = url::Url::parse(spec["repo-url"].as_str()?).ok()?;
    let slug = repository(&repo)?;
    let path = source_path(publication, source)?;
    let prefix = spec["edit-path"].as_str().map(str::to_owned).or_else(|| {
        git(
            &publication.input.asset_base,
            &["rev-parse", "--show-prefix"],
        )
    })?;
    let mode = match repo.host_str()? {
        "github.com" | "www.github.com" => "edit",
        "gitlab.com" | "www.gitlab.com" => "-/edit",
        _ => return None,
    };
    let path = format!("{}/{path}", prefix.trim_matches('/'));
    let path = path.trim_start_matches('/');
    let mut address = repo.join(&format!("/{slug}/{mode}/HEAD/")).ok()?;
    address
        .path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(path.split('/'));
    Some(address.to_string())
}
