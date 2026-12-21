use clap::Parser;

use derive_more::From;

use std::io::{Read, Write};
use std::path::PathBuf;

use umbruch::engine::{Document, DocumentKind, Engine, EngineConfig, LayoutOptions, RenderOptions};
use umbruch::layout;
use umbruch::pdf::PdfALevel;

// musl's malloc is slow for the many small allocations of style and layout (see Cargo.toml).
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser, Debug)]
#[command(name = "umbruch")]
struct Options {
    #[arg(long = "no-compression")]
    no_filter: bool,
    #[arg(long = "crop")]
    crop: bool,
    /// Write an untagged PDF: without the structure tree (the logical structure of the document
    /// for assistive technology, reflow and text extraction) that is derived from the HTML.
    #[arg(long = "no-tags")]
    no_tags: bool,
    /// Write a file that conforms to this level of PDF/A: 1b, 2a, 2b, 2u, 3a, 3b or 3u. The level `a`
    /// needs the structure tree, so it does not go with `--no-tags`. Colours are sRGB (the output
    /// intent is a profile that is made in code), so a CMYK image is an error. PDF/A-1 (1b) does not
    /// allow transparency, colour glyphs or ICC profiles of version 4: a document that needs one is an
    /// error. The other things that PDF/A forbids are not checked.
    #[arg(long = "pdfa", value_name = "LEVEL", value_parser = umbruch::pdf::parse_pdfa_level)]
    pdfa: Option<PdfALevel>,
    /// PNG pages to write, as N or FIRST-LAST (inclusive, starting at one). Defaults to all pages.
    #[cfg(feature = "png-output")]
    #[arg(long, value_name = "RANGE", value_parser = parse_pages, conflicts_with = "serve")]
    pages: Option<std::ops::RangeInclusive<usize>>,
    /// Resolution of PNG output (default: 96 DPI).
    #[cfg(feature = "png-output")]
    #[arg(long, value_name = "DPI", conflicts_with = "serve")]
    png_dpi: Option<u32>,
    /// Write the computed layout as JSON to this file (use `-` for stdout)
    #[arg(long = "dump-layout")]
    dump_layout: Option<PathBuf>,
    /// Write the choices of the paginator as JSON to this file (use `-` for stdout): for every page
    /// what it holds, what it costs and why (room, orphans and widows, avoided breaks, the cost of
    /// the lines), the ways to break its paragraphs that were chosen, and the ones that the
    /// paragraphs had. The values that are tried in experiments are `UMBRUCH_LINE_TOLERANCE` and
    /// `UMBRUCH_VARIANT_TOLERANCE`.
    #[arg(long = "dump-pagination")]
    dump_pagination: Option<PathBuf>,
    /// Evaluate the `data-expected-*` attributes (web-platform-tests `checkLayout`) of the input
    /// document against the computed layout and exit with an error if any expectation fails.
    #[arg(long = "check-layout")]
    check_layout: bool,
    /// Use only the fonts built into Umbruch, not the fonts installed on the system, so that the
    /// output does not depend on the machine. Also enabled by setting the environment variable
    /// `UMBRUCH_NO_SYSTEM_FONTS` (to anything but `0`).
    #[arg(long = "no-system-fonts")]
    no_system_fonts: bool,
    /// A directory with fonts to use in addition to the others (can be given several times)
    #[arg(long = "font-dir")]
    font_dirs: Vec<PathBuf>,
    /// Allow the document to use files (images) from anywhere inside of this directory, instead
    /// of only from the directory of the document
    #[arg(long = "resource-root")]
    resource_root: Option<PathBuf>,
    /// Read the input as XML (an SVG or XHTML document: well-formed, with namespaces). This is the
    /// default for the extensions `.svg`, `.xhtml`, `.xht` and `.xml`.
    #[arg(long = "xml")]
    xml_flag: bool,
    /// Read the input with the HTML parser, which repairs what is not well-formed. This is the
    /// default for every other extension, and for the input `-` (standard input).
    #[arg(long = "html", conflicts_with = "xml_flag")]
    html_flag: bool,
    /// Serve requests on standard input and output instead of converting one file: a request and
    /// response protocol with `Content-Length` framing (`hello`, `measure`, `layout`, `render` and
    /// `shutdown`; see the documentation of `umbruch::server`). Standard error carries the log only.
    #[arg(long = "serve", conflicts_with_all = ["dump_layout", "dump_pagination", "check_layout"])]
    serve: bool,
    /// The input file to process: HTML, or SVG (which may hold HTML and MathML in `foreignObject`).
    /// Use `-` for standard input.
    #[arg(required_unless_present = "serve")]
    input: Option<PathBuf>,
    /// Output path. A .png path produces NAME-1.png, NAME-2.png, etc. Use `-` for stdout.
    #[arg(required_unless_present = "serve")]
    output: Option<PathBuf>,
}

#[derive(Debug, From)]
pub enum Error {
    Io(std::io::Error),
    Layout(String),
}

#[cfg(feature = "png-output")]
fn parse_pages(range: &str) -> Result<std::ops::RangeInclusive<usize>, &'static str> {
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let invalid = "expected a page number or an inclusive range such as 2-4";
    let first = first.parse::<usize>().map_err(|_| invalid)?;
    let last = last.parse::<usize>().map_err(|_| invalid)?;
    if first == 0 || last < first {
        return Err("page numbers must start at one and the range must be in ascending order");
    }
    Ok(first..=last)
}

fn main() -> Result<(), Error> {
    let opt = Options::parse();
    let no_system_fonts = opt.no_system_fonts
        || std::env::var_os("UMBRUCH_NO_SYSTEM_FONTS").is_some_and(|v| !v.is_empty() && v != "0");
    let config = EngineConfig {
        system_fonts: !no_system_fonts,
        font_dirs: opt.font_dirs.clone(),
        resource_root: opt.resource_root.clone(),
    };

    if opt.serve {
        // the warnings of a request come back with its response
        umbruch::server::init_logging();
        let engine = Engine::new(config).map_err(|e| Error::Layout(e.to_string()))?;
        let status = umbruch::server::serve(
            &engine,
            std::io::stdin().lock(),
            std::io::stdout(),
            umbruch::server::Limits::default(),
        );
        std::process::exit(status);
    }

    env_logger::init();
    if opt.no_tags && opt.pdfa.is_some_and(|level| level.needs_tags()) {
        eprintln!(
            "error: PDF/A level `a` needs the structure tree, so it cannot be used with --no-tags"
        );
        std::process::exit(2);
    }
    let engine = Engine::new(config).map_err(|e| Error::Layout(e.to_string()))?;

    let input = opt.input.clone().expect("required unless --serve");
    let output = opt.output.clone().expect("required unless --serve");
    let from_stdin = input.as_os_str() == "-";
    let to_stdout = output.as_os_str() == "-";
    #[cfg(feature = "png-output")]
    let render_png = {
        let render_png = output
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            || (to_stdout && opt.pages.is_some());
        if !render_png && (opt.pages.is_some() || opt.png_dpi.is_some()) {
            eprintln!("error: PNG options require a .png output path or a single page on stdout");
            std::process::exit(2);
        }
        if render_png && (opt.no_filter || opt.no_tags || opt.pdfa.is_some()) {
            eprintln!(
                "error: PNG output cannot be used with --no-compression, --no-tags or --pdfa"
            );
            std::process::exit(2);
        }
        if to_stdout
            && opt
                .pages
                .as_ref()
                .is_some_and(|pages| pages.start() != pages.end())
        {
            eprintln!("error: writing PNG to stdout requires a single page");
            std::process::exit(2);
        }
        render_png
    };
    let stdout_is_dump = [&opt.dump_layout, &opt.dump_pagination]
        .iter()
        .any(|p| p.as_ref().is_some_and(|p| p.as_os_str() == "-"));
    if to_stdout && (stdout_is_dump || opt.check_layout) {
        eprintln!(
            "error: the rendered file is written to standard output, which the other output cannot share"
        );
        std::process::exit(2);
    }

    let (text, input_dir) = if from_stdin {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        (
            String::from_utf8_lossy(&bytes).into_owned(),
            PathBuf::from("."),
        )
    } else {
        let dir = input
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        (
            String::from_utf8_lossy(&std::fs::read(&input)?).into_owned(),
            dir,
        )
    };
    // the parser follows the kind of file: XML for SVG and XHTML, HTML for the rest
    let is_xml = if opt.xml_flag {
        true
    } else if opt.html_flag || from_stdin {
        false
    } else {
        input.extension().is_some_and(|ext| {
            ["svg", "xhtml", "xht", "xml"]
                .iter()
                .any(|xml| ext.eq_ignore_ascii_case(xml))
        })
    };
    let document = Document {
        source: text,
        kind: if is_xml {
            DocumentKind::Xml
        } else {
            DocumentKind::Html
        },
        base_dir: Some(input_dir),
        name: Some(if from_stdin {
            "<stdin>".to_owned()
        } else {
            input.display().to_string()
        }),
    };
    let render_options = RenderOptions {
        layout: LayoutOptions {
            crop: opt.crop,
            page: None,
        },
        no_compression: opt.no_filter,
        no_tags: opt.no_tags,
        pdfa: opt.pdfa,
    };

    layout::report_pagination(opt.dump_pagination.is_some());
    let layout = engine
        .layout(&document, &render_options.layout)
        .map_err(|e| Error::Layout(e.to_string()))?;

    if let Some(report) = layout.missing_glyphs_report() {
        eprintln!("{}", report);
    }

    if let Some(path) = &opt.dump_layout {
        let json = layout.dump_json();
        if path.as_os_str() == "-" {
            print!("{}", json);
        } else {
            std::fs::write(path, json)?;
        }
    }

    if let Some(path) = &opt.dump_pagination {
        let json = layout::take_pagination_report().unwrap_or_default();
        if path.as_os_str() == "-" {
            println!("{}", json);
        } else {
            std::fs::write(path, json)?;
        }
    }

    // the PDF is still written for failing checks so that it can be inspected
    let check_exit_code = if opt.check_layout {
        let report = layout.check();
        for line in &report.unsupported {
            eprintln!("UNSUPPORTED {}", line);
        }
        for line in &report.failures {
            eprintln!("FAIL {}", line);
        }
        println!(
            "checked {} expectations, {} failed",
            report.checked,
            report.failures.len()
        );
        if !report.failures.is_empty() {
            Some(1)
        } else if report.checked == 0 {
            eprintln!("no checkable expectations found");
            Some(2)
        } else {
            None
        }
    } else {
        None
    };

    #[cfg(feature = "png-output")]
    if render_png {
        let document = layout.into_print_pages();
        let count = document.pages.len();
        let range = opt.pages.unwrap_or(1..=count);
        if *range.end() > count {
            return Err(Error::Layout(format!(
                "PNG page {} is out of range ({count} pages)",
                range.end()
            )));
        }
        let dpi = opt.png_dpi.unwrap_or(96);
        for page in range {
            let png = document
                .render_png(page, opt.crop, dpi)
                .map_err(|error| Error::Layout(format!("PNG page {page}: {error}")))?;
            if to_stdout {
                let mut out = std::io::stdout().lock();
                out.write_all(&png)?;
                out.flush()?;
            } else {
                let mut name = output
                    .file_stem()
                    .expect(".png output has a stem")
                    .to_os_string();
                name.push(format!("-{page}.png"));
                let path = output.with_file_name(name);
                std::fs::write(&path, png).map_err(|error| {
                    std::io::Error::new(error.kind(), format!("{}: {error}", path.display()))
                })?;
            }
        }
        if let Some(code) = check_exit_code {
            std::process::exit(code);
        }
        return Ok(());
    }

    // Make the file only once rendering is complete.
    let mut layout = layout;
    let mut bytes = Vec::new();
    if let Err(error) = layout.write_pdf(&render_options, &mut bytes) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
    if to_stdout {
        let mut out = std::io::stdout().lock();
        out.write_all(&bytes)?;
        out.flush()?;
    } else {
        std::fs::write(&output, &bytes)?;
    }

    if let Some(code) = check_exit_code {
        std::process::exit(code);
    }

    Ok(())
}
