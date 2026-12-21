use std::{fs, path::Path, process::Command};

use scriptorium_pdf::{PageDefaults, PrintInput, PrintSettings, RenderError, render};

fn input(root: &Path, html: &str) -> PrintInput {
    PrintInput {
        html: html.into(),
        document_path: "pages/book.html".into(),
        asset_root: root.into(),
        stylesheets: Vec::new(),
        settings: PrintSettings::default(),
    }
}

fn save(job: PrintInput, path: &Path) {
    fs::write(path, render(job).unwrap().bytes).unwrap();
}

fn inspect(command: &str, args: &[&str], pdf: &Path, stdout_file: bool) -> String {
    let mut command = Command::new(command);
    command.args(args).arg(pdf);
    if stdout_file {
        command.arg("-");
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{:?}", output);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn explicit_geometry_and_author_override() {
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("page.pdf");
    let mut job = input(dir.path(), "<p>Example</p>");
    job.settings.page = PageDefaults {
        width: 320.0,
        height: 180.0,
        margins: [12.0; 4],
    };
    save(job.clone(), &pdf);
    assert!(inspect("pdfinfo", &[], &pdf, false).contains("240 x 135 pts"));
    job.html = "<style>@page {size: 200px 100px}</style>Example".into();
    save(job.clone(), &pdf);
    assert!(inspect("pdfinfo", &[], &pdf, false).contains("150 x 75 pts"));
    job.settings.page.width = f32::NAN;
    assert!(matches!(render(job), Err(RenderError::InvalidSettings(_))));
}

#[test]
fn resources_have_explicit_bases_and_never_escape() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("styles/deep")).unwrap();
    fs::write(
        root.path().join("styles/linked.css"),
        "@import 'deep/print.css' print;",
    )
    .unwrap();
    fs::write(
        root.path().join("styles/deep/print.css"),
        "p { background: url(../no%20image.png) }",
    )
    .unwrap();

    let job = input(
        root.path(),
        "<link rel=stylesheet href=../styles/linked.css><p>Text</p>",
    );
    assert!(matches!(
        render(job),
        Err(RenderError::Resource { referrer, url, .. })
            if referrer == "styles/deep/print.css" && url == "../no%20image.png"
    ));
    for url in [
        "%2e%2e/%2e%2e/outside.png",
        "https://example.com/image.png",
        "//example.com/image.png",
        "file:///image.png",
    ] {
        let job = input(root.path(), &format!("<img src='{url}'>"));
        assert!(matches!(
            render(job),
            Err(RenderError::Resource { referrer, url: actual, .. })
                if referrer == "pages/book.html" && actual == url
        ));
    }
    fs::write(
        root.path().join("styles/deep/print.css"),
        "p { color: #008000 }",
    )
    .unwrap();
    let pdf = root.path().join("import.pdf");
    for rel in [
        "stylesheet",
        "stylesheet preload",
        "preload STYLESHEET",
        " stylesheet ",
        "preload\tStyleSheet",
    ] {
        let job = |href| {
            input(
                root.path(),
                &format!("<link rel='{rel}' href='{href}'><p>Imported color</p>"),
            )
        };
        save(job("../styles/linked.css"), &pdf);
        let xml = inspect("pdftohtml", &["-xml", "-i", "-stdout"], &pdf, false);
        assert!(
            xml.contains("color=\"#008000\"") && xml.contains("Imported color"),
            "{rel:?}: {xml}"
        );
        assert!(
            matches!(
                render(job("../styles/missing.css")),
                Err(RenderError::Resource { referrer, url, .. })
                    if referrer == "pages/book.html" && url == "../styles/missing.css"
            ),
            "{rel:?}"
        );
    }
    for rel in [
        "preload",
        "alternate-stylesheet",
        "preload\u{00a0}stylesheet",
    ] {
        let job = input(
            root.path(),
            &format!("<link rel='{rel}' href='../styles/missing.css'><p>Text</p>"),
        );
        assert!(render(job).is_ok(), "{rel:?}");
    }

    let mut job = input(root.path(), "Example");
    job.settings.fallback_fonts.push("fonts/missing.ttf".into());
    assert!(
        matches!(render(job), Err(RenderError::Resource { url, .. }) if url == "/fonts/missing.ttf")
    );
}

#[cfg(unix)]
#[test]
fn symlink_cannot_escape_the_asset_root() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("staged");
    fs::create_dir(&root).unwrap();
    fs::write(parent.path().join("outside.svg"), "<svg/>").unwrap();
    std::os::unix::fs::symlink("../outside.svg", root.join("escape.svg")).unwrap();
    let job = input(&root, "<img src='/escape.svg'>");
    assert!(matches!(
        render(job),
        Err(RenderError::Resource { referrer, url, .. })
            if referrer == "pages/book.html" && url == "/escape.svg"
    ));
}

#[test]
fn numbered_bookmark_and_exact_code_faces() {
    let root = tempfile::tempdir().unwrap();
    for (name, source) in [
        ("regular.ttf", "DejaVuSansMono.ttf"),
        ("bold.ttf", "DejaVuSansMono-Bold.ttf"),
    ] {
        fs::copy(
            Path::new("/usr/share/fonts/truetype/dejavu").join(source),
            root.path().join(name),
        )
        .unwrap();
    }
    let html = r#"<!doctype html><meta charset="utf-8">
        <style>
        @font-face { font-family: Fixture Code; src: url(/regular.ttf); font-weight: 400 }
        @font-face { font-family: Fixture Code; src: url(/bold.ttf); font-weight: 700 }
        h1::before { content: "1"; display: block }
        h1 { bookmark-label: attr(data-outline) }
        pre { font-family: Fixture Code, monospace }
        </style>
        <h1 id="heading" data-outline="1. The heading">The heading</h1>
        <pre>regular <b>def bold</b></pre>"#;
    let pdf = root.path().join("risk.pdf");
    save(input(root.path(), html), &pdf);
    let fonts = inspect("pdffonts", &[], &pdf, false);
    assert!(
        fonts
            .lines()
            .any(|line| line.contains("+DejaVuSansMono ") && line.contains("yes")),
        "{fonts}"
    );
    assert!(
        fonts
            .lines()
            .any(|line| line.contains("+DejaVuSansMono-Bold") && line.contains("yes")),
        "{fonts}"
    );
    let text = inspect("pdftotext", &["-layout"], &pdf, true);
    assert!(text.contains("regular def bold"), "{text}");
    assert!(text.contains("The heading"), "{text}");
    assert!(inspect("pdfinfo", &["-dests"], &pdf, false).contains("heading"));
    let outline = inspect("pdftohtml", &["-xml", "-i", "-stdout"], &pdf, false);
    assert!(outline.contains(">1. The heading</item>"), "{outline}");
}

#[test]
fn explicit_fallback_order_selects_embedded_face() {
    let dir = tempfile::tempdir().unwrap();
    let font_dir = Path::new("/usr/share/fonts/truetype/dejavu");
    let mono = "DejaVuSansMono.ttf";
    let serif = "DejaVuSerif.ttf";
    for name in [mono, serif] {
        fs::copy(font_dir.join(name), dir.path().join(name)).unwrap();
    }
    let pdf = dir.path().join("fallback.pdf");
    let mut job = input(
        dir.path(),
        "<p style='font-family: Unavailable'>Fallback</p>",
    );
    for (first, second, actual) in [
        (mono, serif, "+DejaVuSansMono "),
        (serif, mono, "+DejaVuSerif "),
    ] {
        job.settings.fallback_fonts = vec![first.into(), second.into()];
        save(job.clone(), &pdf);
        let fonts = inspect("pdffonts", &[], &pdf, false);
        assert!(fonts.contains(actual), "{fonts}");
    }
}

#[test]
fn data_svg_resources_resolve_at_the_referring_document() {
    // A data SVG has no directory of its own. Its resource uses the caller's base.
    let root = tempfile::tempdir().unwrap();
    let intended = root.path().join("pages/art");
    fs::create_dir_all(&intended).unwrap();
    fs::create_dir(root.path().join("art")).unwrap();
    let png = |base64: &str| {
        data_url::DataUrl::process(&format!("data:image/png;base64,{base64}"))
            .unwrap()
            .decode_to_vec()
            .unwrap()
            .0
    };
    let red = png(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC",
    );
    let blue = png(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC",
    );
    fs::write(root.path().join("art/mark.png"), blue).unwrap();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><image href="art/mark.png" width="40" height="40"/></svg>"#;
    let percent = percent_encoding::utf8_percent_encode(svg, percent_encoding::NON_ALPHANUMERIC);
    // Fixed base64 encoding of the same fixture.
    let base64 = "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSI0MCIgaGVpZ2h0PSI0MCI+PGltYWdlIGhyZWY9ImFydC9tYXJrLnBuZyIgd2lkdGg9IjQwIiBoZWlnaHQ9IjQwIi8+PC9zdmc+";
    for url in [
        format!("data:image/svg+xml,{percent}"),
        format!("data:image/svg+xml;base64,{base64}"),
    ] {
        let job = || input(root.path(), &format!("<img src='{url}'>"));
        let missing = || {
            assert!(matches!(
                render(job()),
                Err(RenderError::Resource { referrer, url, .. })
                    if referrer == "pages/book.html" && url == "art/mark.png"
            ));
        };
        missing();
        let asset = intended.join("mark.png");
        fs::write(&asset, &red).unwrap();
        let pdf = root.path().join("visible.pdf");
        save(job(), &pdf);
        let output = std::process::Command::new("pdftoppm")
            .args(["-r", "96", "-singlefile"])
            .arg(pdf)
            .output()
            .unwrap();
        assert!(output.status.success());
        let pixels = output
            .stdout
            .splitn(4, |&byte| byte == b'\n')
            .nth(3)
            .unwrap();
        assert!(
            pixels
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|pixel| **pixel == [255, 0, 0])
                .count()
                > 900
        );
        assert!(!pixels.as_chunks::<3>().0.contains(&[0, 0, 255]));
        fs::remove_file(asset).unwrap();
        missing();
    }
}

#[test]
fn svg_presentation_urls_use_css_tokens_and_the_referring_path() {
    let root = tempfile::tempdir().unwrap();
    let staged = root.path();
    // Valid decoys at the root and beside the HTML, but never at the SVG's base.
    let decoy = r#"<svg xmlns="http://www.w3.org/2000/svg"><defs><linearGradient id="Paint"><stop stop-color="blue"/></linearGradient></defs></svg>"#;
    fs::create_dir_all(staged.join("pages/art")).unwrap();
    fs::write(staged.join("Paint.svg"), decoy).unwrap();

    let assert_missing = |html: &str, expected_referrer: &str| {
        let result = render(input(staged, html));
        assert!(
            matches!(
                result,
                Err(RenderError::Resource { ref referrer, ref url, .. })
                    if referrer == expected_referrer && url == "Paint.svg#Paint"
            ),
            "expected missing Paint.svg#Paint from {expected_referrer}: {:?}",
            result.map(|pdf| pdf.bytes.len())
        );
    };
    for (function, encoded) in [("url", "dXJs"), ("URL", "VVJM"), ("uRl", "dVJs")] {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="  {function}(Paint.svg#Paint)"/></svg>"#
        );
        let percent =
            percent_encoding::utf8_percent_encode(&svg, percent_encoding::NON_ALPHANUMERIC);
        // The two leading spaces align the three-letter function on a base64 boundary.
        let base64 = format!(
            "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjxyZWN0IGZpbGw9IiAg{encoded}KFBhaW50LnN2ZyNQYWludCkiLz48L3N2Zz4="
        );
        for url in [
            format!("data:image/svg+xml,{percent}"),
            format!("data:image/svg+xml;base64,{base64}"),
        ] {
            assert_missing(&format!("<img src='{url}'>"), "pages/book.html");
        }
    }

    // Quoting, an escaped function name and an inline style all use the CSS lexer.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><rect stroke="u\72 l('Paint.svg#Paint')"/></svg>"#;
    assert_missing(svg, "pages/book.html");
    assert_missing(
        r#"<svg><rect style="fill: UrL( 'Paint.svg#Paint' )"/></svg>"#,
        "pages/book.html",
    );

    fs::write(staged.join("pages/Paint.svg"), decoy).unwrap();
    fs::write(staged.join("pages/art/shape.svg"), svg).unwrap();
    assert_missing(r#"<img src="art/shape.svg">"#, "pages/art/shape.svg");
}

#[test]
fn svg_local_paint_and_metadata_survive_resource_validation() {
    let root = tempfile::tempdir().unwrap();
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40">
      <metadata>url(ignored-text.svg)</metadata>
      <defs><linearGradient id="Paint"><stop stop-color="#ff0000"/></linearGradient></defs>
      <rect width="40" height="40" data-label="url(ignored-attribute.svg)" fill="url(#Paint)"/>
    </svg>"##;
    let percent = percent_encoding::utf8_percent_encode(svg, percent_encoding::NON_ALPHANUMERIC);
    fs::create_dir(root.path().join("pages")).unwrap();
    fs::write(root.path().join("pages/shape.svg"), svg).unwrap();
    let pdf = root.path().join("paint.pdf");
    for html in [
        svg.to_owned(),
        format!("<img src='data:image/svg+xml,{percent}'>"),
        "<img src='shape.svg'>".into(),
    ] {
        save(input(root.path(), &html), &pdf);
        let output = Command::new("pdftoppm")
            .args(["-r", "96", "-singlefile"])
            .arg(&pdf)
            .output()
            .unwrap();
        assert!(output.status.success());
        let pixels = output
            .stdout
            .splitn(4, |&byte| byte == b'\n')
            .nth(3)
            .unwrap();
        let red_pixels = pixels
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|pixel| **pixel == [255, 0, 0])
            .count();
        assert!(
            red_pixels > 900,
            "expected red local paint: {red_pixels} pixels"
        );
    }
}

#[test]
fn prepared_listings_keep_raw_order_across_page_breaks() {
    let root = tempfile::tempdir().unwrap();
    let pdf = root.path().join("listing.pdf");
    for lines in [1, 24] {
        let listing = (1..=lines)
            .map(|line| format!("<span>LISTING {line:02}</span>\n"))
            .collect::<String>();
        let html = format!(
            r#"<!doctype html><meta charset="utf-8">
            <style>
            @page {{ size: 300px 240px; margin: 24px }}
            .hl, .output {{ background: #eee; border: 1px solid #ccc; padding: 6px }}
            .codeblock {{ position: relative }}
            .hl {{ overflow: hidden }}
            .hl pre {{ margin: 0; white-space: pre-wrap }}
            .codeblock {{ position: static }}
            .hl, .output {{ overflow: visible }}
            </style>
            <div class="codeblock"><span class="code-src"><div class="hl"><pre>{listing}</pre></div></span></div>
            <pre class="output">OUTPUT SECOND</pre><p>PARAGRAPH THIRD</p>"#
        );
        save(input(root.path(), &html), &pdf);
        for mode in ["-raw", "-layout"] {
            let text = inspect("pdftotext", &[mode], &pdf, true);
            let pages: Vec<_> = text
                .split('\x0c')
                .filter(|p| !p.trim().is_empty())
                .collect();
            assert!(pages[0].contains("LISTING 01"), "{text}");
            if lines > 1 {
                assert!(!pages[0].contains("LISTING 24"), "{text}");
            } else {
                assert_eq!(pages.len(), 1, "{text}");
            }
            let actual: Vec<_> = text
                .split(['\n', '\x0c'])
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            let mut expected: Vec<_> = (1..=lines)
                .map(|line| format!("LISTING {line:02}"))
                .collect();
            expected.extend(["OUTPUT SECOND".into(), "PARAGRAPH THIRD".into()]);
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn fits_flexible_svg_without_changing_explicit_geometry_or_hiding_other_overflow() {
    let root = tempfile::tempdir().unwrap();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="90" viewBox="0 0 200 90">
        <rect width="200" height="90" fill="navy"/>
        <text x="12" y="24" fill="white" font-size="16">Figure label</text>
      </svg>"#;
    let asset = root.path().join("diagram.svg");
    fs::create_dir(root.path().join("pages")).unwrap();
    fs::write(&asset, svg).unwrap();
    let job = |content: &str| {
        input(
            root.path(),
            &format!(
                r#"
        <style>
          @page {{ size: 300px 170px; margin: 0 }}
          body {{ margin: 0; font: 16px sans-serif }}
          [data-fixed-frame] {{ height: 110px; width: 280px; overflow: hidden }}
          p {{ margin: 0; line-height: 20px }}
          img {{ display: block }}
        </style>
        <div data-fixed-frame="1">{content}</div><p>Slide counter</p>
    "#
            ),
        )
    };
    let fitted = render(job(
        r#"<img src="/diagram.svg"><p>Body first</p><p>Body last</p>"#,
    ))
    .unwrap();
    assert!(
        !fitted
            .diagnostics
            .iter()
            .any(|d| d.message.contains("overflows"))
    );
    let pdf = root.path().join("fitted.pdf");
    fs::write(&pdf, fitted.bytes).unwrap();
    let text = inspect("pdftotext", &["-layout"], &pdf, true);
    for marker in ["Figure label", "Body first", "Body last", "Slide counter"] {
        assert!(text.contains(marker), "{marker}: {text}");
    }

    for content in [
        r#"<img src="/diagram.svg" style="height: 90px"><p>Body first</p><p>Body last</p>"#,
        r#"<div style="height: 140px"></div><p>Deliberate overflow</p>"#,
    ] {
        let output = render(job(content)).unwrap();
        assert!(
            output
                .diagnostics
                .iter()
                .any(|d| d.message.contains("slide 1 overflows"))
        );
    }
    assert_eq!(fs::read_to_string(asset).unwrap(), svg);
}

#[test]
fn compacts_only_the_theme_title_gap_when_it_prevents_fixed_frame_overflow() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("pages")).unwrap();
    let job = |spacer: u32, authored_title: &str| {
        input(
            root.path(),
            &format!(
                r#"
                <style>
                  @page {{ size: 300px 170px; margin: 0 }}
                  body {{ margin: 0; font: 16px sans-serif }}
                  .slide-body {{ height: 100px; width: 280px; overflow: hidden }}
                  h2 {{ margin: 0; line-height: 28px; border-bottom: 2px solid;
                    padding-bottom: var(--deck-title-rule-gap, 3mm) }}
                  .slide-body[data-compact-slide-title] {{ --deck-title-rule-gap: 1.5mm }}
                  p {{ margin: 0; line-height: 20px }}
                </style>
                <div class="slide content"><div class="slide-body" data-fixed-frame="1">
                  <h2 {authored_title}>Content title</h2>
                  <div style="height: {spacer}px"></div><p>Last line with descenders</p>
                </div></div><p>Slide counter</p>
                "#
            ),
        )
    };
    let fits = render(job(41, "")).unwrap();
    assert!(
        !fits
            .diagnostics
            .iter()
            .any(|d| d.message.contains("overflows"))
    );
    let pdf = root.path().join("fitted-title.pdf");
    fs::write(&pdf, fits.bytes).unwrap();
    let extracted = inspect("pdftotext", &["-layout"], &pdf, true);
    for text in [
        "Content title",
        "Last line with descenders",
        "Slide counter",
    ] {
        assert!(extracted.contains(text), "{text}: {extracted}");
    }

    for (spacer, authored) in [(41, r#"style="padding-bottom: 3mm""#), (65, "")] {
        let overflow = render(job(spacer, authored)).unwrap();
        assert!(
            overflow
                .diagnostics
                .iter()
                .any(|d| d.message.contains("slide 1 overflows"))
        );
    }
}

#[test]
fn mixed_script_fallback_keeps_the_selected_face() {
    use std::collections::HashMap;

    let root = tempfile::tempdir().unwrap();
    let font = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../themes/base/assets/fonts/serif-400.woff2");
    fs::copy(&font, root.path().join("serif.woff2")).unwrap();
    let html = r#"<!doctype html><meta charset="utf-8"><title>Fallback</title>
        <style>
        @font-face { font-family: Selected; font-weight: 400; font-style: normal; src: url(/serif.woff2) format("woff2"); }
        body { font-family: Selected, serif; }
        </style>
        <p>CONTROL The surrounding letters use the selected body family.</p>
        <p>MIXED The surrounding letters use the selected body family alongside these symbols √ ⇑ ∑ ⁴.</p>
        <p>ADVERSE pre⇑post and one⁴two stay selected.</p>
        <p>SEPARATE The surrounding letters use the selected body family alongside these symbols <span style="font-family: monospace">√ ⇑ ∑ ⁴</span>.</p>
        <p>SHAPE office affine ffi flow stays selected.</p>
        <p>BIDI before office بعد and after.</p>
        <p>COMBINING e&#x0301; a&#x0308; and n&#x0303; stay selected.</p>"#;
    let pdf = root.path().join("fallback.pdf");
    save(input(root.path(), html), &pdf);
    let xml = inspect("pdftohtml", &["-xml", "-i", "-stdout"], &pdf, false);
    let text = inspect("pdftotext", &[], &pdf, true);
    let attr = |line: &str, name: &str| -> Option<String> {
        let key = format!("{name}=\"");
        let start = line.find(&key)? + key.len();
        let end = start + line[start..].find('"')?;
        Some(line[start..end].to_string())
    };
    let mut fonts = HashMap::new();
    for line in xml.lines().filter(|line| line.contains("<fontspec ")) {
        if let (Some(id), Some(family)) = (attr(line, "id"), attr(line, "family")) {
            fonts.insert(id, family);
        }
    }
    let family_of = |prefix: &str| -> String {
        for line in xml.lines().filter(|line| line.contains("<text ")) {
            let start = line.find('>').unwrap() + 1;
            let end = line.find("</text>").unwrap();
            let content = &line[start..end];
            if content.starts_with(prefix) {
                let font = attr(line, "font").unwrap();
                return fonts.get(&font).unwrap().clone();
            }
        }
        panic!("no text starts with {prefix:?} in {xml}");
    };
    for prefix in [
        "CONTROL ",
        "MIXED ",
        "ADVERSE ",
        "SEPARATE ",
        "SHAPE ",
        "BIDI ",
        "COMBINING ",
    ] {
        let family = family_of(prefix);
        assert!(
            family.contains("SourceSerif4"),
            "{prefix:?}: {family}\n{xml}"
        );
    }
    let selected_after_symbol = xml
        .lines()
        .filter(|line| line.contains("<text "))
        .any(|line| {
            let start = line.find('>').unwrap() + 1;
            let end = line.find("</text>").unwrap();
            let content = &line[start..end];
            content.contains("post and one")
                && fonts
                    .get(&attr(line, "font").unwrap())
                    .unwrap()
                    .contains("SourceSerif4")
        });
    assert!(selected_after_symbol, "{xml}");
    let mut symbol_families = Vec::new();
    let mut arabic_families = Vec::new();
    for line in xml.lines().filter(|line| line.contains("<text ")) {
        let start = line.find('>').unwrap() + 1;
        let end = line.find("</text>").unwrap();
        let content = &line[start..end];
        let family = fonts.get(&attr(line, "font").unwrap()).unwrap().clone();
        if content.trim() == "⇑" {
            symbol_families.push(family.clone());
        }
        if content
            .chars()
            .any(|ch| ('\u{0600}'..='\u{06ff}').contains(&ch))
        {
            arabic_families.push(family);
        }
    }
    assert!(!symbol_families.is_empty(), "{xml}");
    assert!(
        symbol_families
            .iter()
            .all(|family| !family.contains("SourceSerif4")),
        "{xml}"
    );
    assert!(!arabic_families.is_empty(), "{xml}");
    assert!(
        arabic_families
            .iter()
            .all(|family| !family.contains("SourceSerif4")),
        "{xml}"
    );
    for expected in [
        "CONTROL The surrounding letters use the selected body family.",
        "SHAPE office affine ffi flow stays selected.",
        "COMBINING",
        "stay selected.",
    ] {
        assert!(
            text.contains(expected),
            "{expected:?} missing from {text:?}"
        );
    }
    assert!(text.contains("after."), "{text:?}");
    assert!(
        text.contains('√') && text.contains('⇑') && text.contains('∑') && text.contains('⁴'),
        "{text:?}"
    );
}

fn raster(pdf: &Path, page: usize) -> (usize, usize, Vec<u8>) {
    let page = page.to_string();
    let output = Command::new("pdftoppm")
        .args(["-r", "96", "-f", &page, "-l", &page, "-singlefile"])
        .arg(pdf)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let raw = output.stdout;
    let header_end = raw
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .nth(2)
        .unwrap()
        .0
        + 1;
    let header = std::str::from_utf8(&raw[..header_end]).unwrap();
    let mut lines = header.lines();
    assert_eq!(lines.next(), Some("P6"));
    let mut dimensions = lines.next().unwrap().split_whitespace();
    let width: usize = dimensions.next().unwrap().parse().unwrap();
    let height: usize = dimensions.next().unwrap().parse().unwrap();
    assert_eq!(lines.next(), Some("255"));
    let pixels = raw[header_end..].to_vec();
    assert_eq!(pixels.len(), width * height * 3);
    (width, height, pixels)
}

fn color_bounds(
    width: usize,
    pixels: &[u8],
    color: impl Fn(u8, u8, u8) -> bool,
) -> Option<(usize, usize, usize, usize)> {
    let mut bounds: Option<(usize, usize, usize, usize)> = None;
    for (index, pixel) in pixels.as_chunks::<3>().0.iter().enumerate() {
        if !color(pixel[0], pixel[1], pixel[2]) {
            continue;
        }
        let x = index % width;
        let y = index / width;
        bounds = Some(match bounds {
            None => (x, x, y, y),
            Some((left, right, top, bottom)) => {
                (left.min(x), right.max(x), top.min(y), bottom.max(y))
            }
        });
    }
    bounds
}

#[test]
fn inline_svg_max_width_tracks_the_width_of_the_page_it_is_on() {
    let root = tempfile::tempdir().unwrap();
    let pdf = root.path().join("named-page.pdf");
    let formula = |natural: u32| {
        format!(
            r##"<div class="math-display"><svg xmlns="http://www.w3.org/2000/svg" width="{natural}" height="20" viewBox="0 0 {natural} 20"><rect width="{natural}" height="20" fill="#ff0000"/></svg></div>"##
        )
    };
    let style = r#"
        @page { size: 400px 200px; margin: 40px }
        @page wide { size: 400px 200px; margin: 0 }
        body { margin: 0; font: 16px sans-serif }
        .wide { page: wide; break-after: page }
        .math-display { text-align: center; margin: 10px 0 }
        .math-display svg { max-width: 100% }
        p { margin: 0 }
    "#;
    let document = |body: &str| {
        format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><style>{style}</style></head><body>{body}</body></html>"
        )
    };
    let page_bounds = |html: &str, page: usize| {
        save(input(root.path(), html), &pdf);
        let text = inspect("pdftotext", &["-layout"], &pdf, true);
        assert!(text.contains("After the formula"), "{text}");
        let (width, _, pixels) = raster(&pdf, page);
        color_bounds(width, &pixels, |r, g, b| r > 180 && g < 120 && b < 120)
            .expect("the formula must be drawn")
    };
    // A wide named page before the formula must not leave the formula sized for the wide
    // page when it is printed in the normal page's narrower content box.
    for (natural, expected) in [(360, (40, 360)), (100, (150, 250)), (600, (40, 360))] {
        let html = document(&format!(
            "<div style=\"page:wide;break-after:page\">Wide page</div>{}\
             <p>After the formula.</p>",
            formula(natural)
        ));
        let (left, right, _, _) = page_bounds(&html, 2);
        assert!(
            (left as i32 - expected.0).abs() <= 2 && (right as i32 - expected.1).abs() <= 2,
            "natural {natural}: formula at {left}..={right}, expected {expected:?}"
        );
    }
    // The same page width alone is a control: the formula shrinks to the content box.
    let single = document(&format!("{}<p>After the formula.</p>", formula(360)));
    let (left, right, _, _) = page_bounds(&single, 1);
    assert!(
        (left as i32 - 40).abs() <= 2 && (right as i32 - 360).abs() <= 2,
        "single width: formula at {left}..={right}"
    );
    // A formula on the wide named page keeps the wide page's width when it comes first.
    let wide_first = document(&format!(
        "<div style=\"page:wide;break-after:page\">{}<p>After the formula.</p></div>\
         <p>Normal page.</p>",
        formula(360)
    ));
    save(input(root.path(), &wide_first), &pdf);
    let (width, _, pixels) = raster(&pdf, 1);
    let (left, right, _, _) = color_bounds(width, &pixels, |r, g, b| r > 180 && g < 120 && b < 120)
        .expect("the formula must be drawn");
    assert!(
        (left as i32 - 20).abs() <= 2 && (right as i32 - 380).abs() <= 2,
        "wide page: formula at {left}..={right}"
    );
}

#[test]
fn justified_lines_stretch_nowrap_spaces_without_crossing_the_margin() {
    let root = tempfile::tempdir().unwrap();
    let pdf = root.path().join("justify.pdf");
    let style = r#"
        @page { size: 400px 200px; margin: 40px }
        body { margin: 0; font: 16px sans-serif }
        p { margin: 0; text-align: justify; hyphens: none; line-height: 22px }
    "#;
    let pdf_bounds = |body: &str| {
        let html = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><style>{style}</style></head><body>{body}</body></html>"
        );
        save(input(root.path(), &html), &pdf);
        let text = inspect("pdftotext", &["-raw"], &pdf, true);
        let (width, _, pixels) = raster(&pdf, 1);
        let bounds = color_bounds(width, &pixels, |r, g, b| r < 128 && g < 128 && b < 128)
            .expect("the text must be drawn");
        (bounds, text)
    };
    let words = "Supercalifragilistic alpha beta gamma delta epsilonzeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau.";
    let adverse = "<p>Supercalifragilistic <span style=\"white-space:nowrap\">alpha beta gamma delta</span> epsilonzeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau.</p>".to_string();
    let ((left, right, _, _), text) = pdf_bounds(&adverse);
    assert!(
        text.split_whitespace().collect::<Vec<_>>().join(" ")
            == words.split_whitespace().collect::<Vec<_>>().join(" "),
        "{text}"
    );
    assert!(left >= 38, "text starts before the left margin: {left}");
    assert!(
        right <= 362,
        "justified text crosses the right margin: {right} (starts at {left})"
    );
    assert!(
        right >= 350,
        "the justified line does not reach the margin: {right}"
    );
    // The same paragraph without the nowrap span is the normal control.
    let control = format!("<p>{words}</p>");
    let ((left, right, _, _), _) = pdf_bounds(&control);
    assert!(
        left >= 38 && (350..=362).contains(&right),
        "{left}..={right}"
    );
    // A nowrap span alone on the last line is not stretched: it stays inside the margin.
    let last_line = r#"<p style="text-align:justify"><span style="white-space:nowrap">alpha beta gamma delta</span></p>"#;
    let ((left, right, _, _), _) = pdf_bounds(last_line);
    assert!(left >= 38 && right <= 362, "{left}..={right}");
    // The same nowrap span with no spaces cannot be over- or under-stretched.
    let single_word = "<p>Supercalifragilistic <span style=\"white-space:nowrap\">alpha</span> beta gamma delta epsilonzeta eta theta iota kappa lambda mu nu xi omicron pi rho sigma tau.</p>";
    let ((left, right, _, _), _) = pdf_bounds(single_word);
    assert!(left >= 38 && right <= 362, "{left}..={right}");
}
