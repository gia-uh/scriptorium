use std::{env, fs, path::PathBuf};

use scriptorium_pdf::{PageDefaults, PrintInput, PrintSettings, RenderError, Stylesheet, render};

const HTML: &str = include_str!("../fixture/book.html");
const PRINT_PROBE: &str = include_str!("../fixture/print-probe.html");
const BASE: &str = include_str!("../fixture/base.css");
const PRINT: &str = include_str!("../fixture/print.css");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [root, output, mode] = env::args_os()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "usage: scriptorium-pdf-consumer ROOT OUTPUT MODE")?;
    let mode = mode.to_str().ok_or("mode must be UTF-8")?;
    let mut stylesheets = vec![
        Stylesheet {
            path: "styles/base.css".into(),
            css: BASE.into(),
        },
        Stylesheet {
            path: "styles/print.css".into(),
            css: PRINT.into(),
        },
    ];
    let mut settings = PrintSettings::default();
    match mode {
        "defaults" => {}
        "probe" => stylesheets.clear(),
        "reverse" => stylesheets.reverse(),
        "explicit" | "image" | "font" => {
            settings.page = PageDefaults {
                width: 240.0,
                height: 160.0,
                margins: [12.0; 4],
            };
        }
        _ => return Err(format!("unknown mode {mode}").into()),
    }
    let job = PrintInput {
        html: if mode == "probe" { PRINT_PROBE } else { HTML }.into(),
        document_path: "pages/book.html".into(),
        asset_root: PathBuf::from(root),
        stylesheets,
        settings,
    };
    let expected = match mode {
        "image" => Some("art/mark.png"),
        "font" => Some("fonts/test.ttf"),
        _ => None,
    };
    match (expected, render(job)) {
        (None, Ok(pdf)) => {
            for diagnostic in pdf.diagnostics {
                eprintln!("{}", diagnostic.message);
            }
            fs::write(output, pdf.bytes)?;
        }
        (Some(expected), Err(RenderError::Resource { referrer, url, .. }))
            if referrer == "styles/print.css" && url == expected =>
        {
            println!("Required resource {url:?} is missing from {referrer:?}");
        }
        (Some(expected), observed) => {
            return Err(format!("expected {expected:?}; got {observed:?}").into());
        }
        (None, Err(error)) => return Err(error.into()),
    }
    Ok(())
}
