#![deny(missing_docs)]
//! Render complete HTML and staged local assets with stock Umbruch.
//!
//! Logical paths are nonempty, root-relative UTF-8 paths, using forward
//! slashes and no dot components. Write them as literal paths. Resource URLs
//! use UTF-8 percent encoding and resolve against the logical referrer;
//! a leading slash means the staged root. Symlinks may resolve inside the
//! root. Keep the staging tree stable for the duration of a call.
//!
//! Document styles retain their order. Supplied sheets follow them as author
//! styles in list order. Page defaults precede the document cascade. Data URLs,
//! same-document fragments and outbound hyperlinks retain their meaning.
//! Relative dependencies in a data SVG use the logical path of the resource
//! that supplied the data URL. SVG resource nesting is limited to 32 levels.

mod font_identity;
mod prepare;

use std::path::PathBuf;
use std::sync::OnceLock;

use umbruch::engine::{Document, DocumentKind, Engine, EngineConfig, RenderOptions};

/// A complete print job, with no compiler or browser state.
#[derive(Debug, Clone)]
pub struct PrintInput {
    /// Complete UTF-8 HTML document.
    pub html: String,
    /// Logical location of the HTML. The file itself need not exist.
    pub document_path: String,
    /// Additional author stylesheets in cascade order. May be empty.
    pub stylesheets: Vec<Stylesheet>,
    /// Absolute directory containing permitted dependencies.
    pub asset_root: PathBuf,
    /// Default geometry and explicit fallback fonts.
    pub settings: PrintSettings,
}

/// Author stylesheet supplied independently of the HTML.
#[derive(Debug, Clone)]
pub struct Stylesheet {
    /// Complete UTF-8 CSS.
    pub css: String,
    /// Logical location used for imports, images and fonts. Need not exist.
    pub path: String,
}

/// Default print settings. Author `@page` rules can override geometry.
#[derive(Debug, Clone, Default)]
pub struct PrintSettings {
    /// Default page geometry.
    pub page: PageDefaults,
    /// Ordered, root-relative paths to individual fallback font faces.
    /// Empty by default. These are tried in order after the requested CSS
    /// families and before Umbruch's last-resort built-in coverage.
    /// Use author `@font-face` rules to select an exact family, style or weight.
    pub fallback_fonts: Vec<String>,
}

/// Default page dimensions and margins in CSS pixels (96 pixels per inch).
#[derive(Debug, Clone, Copy)]
pub struct PageDefaults {
    /// Page width, finite and in (0, 100000].
    pub width: f32,
    /// Page height, finite and in (0, 100000].
    pub height: f32,
    /// Top, right, bottom and left. Finite, nonnegative, with each opposite
    /// pair strictly smaller than the corresponding dimension.
    pub margins: [f32; 4],
}

impl Default for PageDefaults {
    /// A4 (210 × 297 mm) with 8 CSS-pixel margins.
    fn default() -> Self {
        Self {
            width: 210.0 * 96.0 / 25.4,
            height: 297.0 * 96.0 / 25.4,
            margins: [8.0; 4],
        }
    }
}

/// A completed PDF and diagnostics for this render.
#[derive(Debug)]
pub struct PdfOutput {
    /// Complete PDF file.
    pub bytes: Vec<u8>,
    /// Nonfatal stock renderer warnings and diagnostic availability notices.
    pub diagnostics: Vec<Diagnostic>,
}

/// A nonfatal condition reported during rendering.
#[derive(Debug)]
pub struct Diagnostic {
    /// Human-readable message. The wording can change with the renderer.
    pub message: String,
}

/// A job that could not be completed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RenderError {
    /// Invalid page defaults.
    #[error("invalid print settings: {0}")]
    InvalidSettings(String),
    /// Malformed logical document, stylesheet or fallback path.
    #[error("invalid logical path: {0:?}")]
    InvalidPath(String),
    /// The explicit asset root is relative, unavailable or not a directory.
    #[error("asset root must be an accessible absolute directory")]
    InvalidAssetRoot,
    /// A required resource could not be resolved or read within the root.
    #[error("resource {url:?} referred to by {referrer:?}: {reason}")]
    Resource {
        /// Logical document or stylesheet path that supplied the reference.
        referrer: String,
        /// Original resource reference.
        url: String,
        /// Reason the resource could not be used.
        reason: String,
    },
    /// A private per-render staging file could not be created.
    #[error("could not prepare render: {0}")]
    Preparation(#[from] std::io::Error),
    /// The stock engine could not initialize, lay out the document or write PDF.
    #[error("PDF engine: {0}")]
    Engine(String),
}

/// Forward a host logger's Umbruch records to the current render's diagnostic
/// sink. Returns whether a render captured the record. A process without a
/// logger gets a warning-only logger on its first render.
pub fn capture_log(record: &log::Record<'_>) -> bool {
    record.level() <= log::Level::Warn
        && (record.target() == "umbruch" || record.target().starts_with("umbruch::"))
        && umbruch::engine::note_warning(record.args().to_string())
}

struct WarningLogger;

impl log::Log for WarningLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        capture_log(record);
    }

    fn flush(&self) {}
}

static WARNING_LOGGER: WarningLogger = WarningLogger;

/// Render PDF bytes for the job. Default fonts come from the stock embedded
/// set; system discovery is disabled. Local resource reads are confined to
/// the explicit staged root, and the renderer receives a private copy.
pub fn render(input: PrintInput) -> Result<PdfOutput, RenderError> {
    render_with_page_count(input).map(|(output, _)| output)
}

/// Render the print job and return the actual page count reported by the engine.
pub fn render_with_page_count(input: PrintInput) -> Result<(PdfOutput, usize), RenderError> {
    let page = input.settings.page;
    let [top, right, bottom, left] = page.margins;
    if [page.width, page.height]
        .into_iter()
        .any(|value| !value.is_finite() || value <= 0.0 || value > 100_000.0)
        || page
            .margins
            .into_iter()
            .any(|value| !value.is_finite() || value < 0.0)
        || top + bottom >= page.height
        || left + right >= page.width
    {
        return Err(RenderError::InvalidSettings(
            "invalid page dimensions or margins".into(),
        ));
    }

    let fixed_frames = input.html.contains("data-fixed-frame=");
    let prepared = prepare::prepare(input)?;
    static LOGGER_INSTALLED: OnceLock<bool> = OnceLock::new();
    let installed = LOGGER_INSTALLED.get_or_init(|| {
        log::set_logger(&WARNING_LOGGER).is_ok() && {
            log::set_max_level(log::LevelFilter::Warn);
            true
        }
    });
    let engine = Engine::new(EngineConfig {
        system_fonts: false,
        font_dirs: Vec::new(),
        resource_root: None,
    })
    .map_err(|error| RenderError::Engine(error.to_string()))?;
    let defaults = format!(
        "@page {{ size: {}px {}px; margin: {top}px {right}px {bottom}px {left}px; }}{}",
        page.width, page.height, prepared.font_css
    );
    let mut warnings = engine.set_stylesheet(&defaults, Some(prepared.directory.path()));
    let mut document = Document::new(prepared.html, DocumentKind::Html);
    document.base_dir = Some(prepared.directory.path().to_path_buf());
    document.name = Some(prepared.document_path);
    let options = RenderOptions::default();
    let (bytes, pages) = if fixed_frames {
        let (captured, result) = umbruch::engine::capture_warnings(|| {
            let mut layout = engine.layout(&document, &options.layout)?;
            let overflow = fixed_frame_warnings(&layout)?;
            let missing = layout.missing_glyphs_report();
            let mut bytes = Vec::new();
            let (pages, _) = layout.write_pdf(&options, &mut bytes)?;
            Ok::<_, umbruch::engine::Error>((bytes, pages, overflow, missing))
        });
        let (bytes, pages, overflow, missing) =
            result.map_err(|error| RenderError::Engine(error.to_string()))?;
        warnings.extend(captured);
        warnings.extend(overflow);
        warnings.extend(missing);
        (bytes, pages)
    } else {
        let output = engine
            .render(&document, &options)
            .map_err(|error| RenderError::Engine(error.to_string()))?;
        warnings.extend(output.warnings);
        (output.pdf, output.pages)
    };
    if !installed {
        warnings.push("A host logger is installed; forward Umbruch records with capture_log to collect its warnings.".into());
    }
    Ok((
        PdfOutput {
            bytes,
            diagnostics: warnings
                .into_iter()
                .map(|message| Diagnostic { message })
                .collect(),
        },
        pages,
    ))
}

fn fixed_frame_warnings(
    layout: &umbruch::engine::LayoutResult,
) -> Result<Vec<String>, umbruch::engine::Error> {
    use umbruch::layout::query::QueryOptions;
    const EDGE_TOLERANCE: f64 = 0.5;
    let frames = layout.query(
        "[data-fixed-frame]",
        &QueryOptions {
            attributes: vec!["data-fixed-frame".into()],
            lines: false,
        },
    )?;
    let mut warnings = Vec::new();
    for frame in frames {
        let Some(number) = frame["attributes"]["data-fixed-frame"]
            .as_str()
            .and_then(|value| value.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(bounds) = frame["fragments"]
            .as_array()
            .and_then(|boxes| boxes.first())
        else {
            continue;
        };
        let page = bounds["page"].as_u64();
        let left = bounds["x"].as_f64().unwrap_or_default();
        let right = left + bounds["width"].as_f64().unwrap_or_default();
        let top = bounds["y"].as_f64().unwrap_or_default();
        let bottom = top + bounds["height"].as_f64().unwrap_or_default();
        let children = layout.query(
            &format!("[data-fixed-frame='{number}'] *"),
            &QueryOptions {
                lines: true,
                ..QueryOptions::default()
            },
        )?;
        let overflow = children
            .iter()
            .flat_map(|child| {
                child["lines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(child["fragments"].as_array().into_iter().flatten())
            })
            .any(|fragment| {
                let x = fragment["x"].as_f64().unwrap_or_default();
                let y = fragment["y"].as_f64().unwrap_or_default();
                fragment["page"].as_u64() != page
                    || x < left - EDGE_TOLERANCE
                    || x + fragment["width"].as_f64().unwrap_or_default() > right + EDGE_TOLERANCE
                    || y < top - EDGE_TOLERANCE
                    || y + fragment["height"].as_f64().unwrap_or_default() > bottom + EDGE_TOLERANCE
            });
        if overflow {
            warnings.push(format!("slide {number} overflows its fixed content area; shorten its content or move some of it to a new authored slide"));
        }
    }
    Ok(warnings)
}
