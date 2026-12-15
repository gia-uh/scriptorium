use scriptorium_core::{Input, Options, compile};
use std::{fs, path::PathBuf};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ordered")
}

#[test]
fn compiles_ordered_sources_to_a_document() {
    let base = fixture();
    let input = Input::load(base.join("scriptorium.yaml")).unwrap();
    assert_eq!(input.sources.len(), 3);
    assert_eq!(input.sources[1].path, input.sources[2].path);
    let publication = compile(input, &Options::default()).unwrap();
    let html = publication.html().unwrap();
    assert!(html.contains("Shared value") && !html.contains("Discarded chapter metadata"));
    assert!(!html.contains("Ignored comment"));
    assert!(html.contains("<aside class=\"test-panel\"><strong>Test panel</strong>"));
    assert!(html.contains("id=\"methods-2\""));
    assert!(html.contains("href=\"#fig-demo\""));
    assert!(html.contains("id=\"cite-1\""));
    assert!(html.contains("<code>@fig-literal</code>"));
    assert!(html.contains("@fig-literal and a [~literal]"));
    assert_eq!(html.matches("<tbody>").count(), 2);
    assert_eq!(html.matches("<td>").count(), 160);
    assert_eq!(html.matches("class=\"math-display\"").count(), 2);
    assert!(
        html.contains("<svg")
            && html.contains("<path")
            && !html.contains("<code class=\"math-err\"")
    );
    assert!(html.contains("<img src=\"images/x.png\""));
    assert_eq!(publication.assets[0].path, base.join("images/x.png"));
    for occurrence in [1, 2] {
        assert!(publication.blocks.iter().any(|block| {
            block.heading.is_some()
                && block
                    .origin
                    .as_ref()
                    .is_some_and(|origin| origin.occurrence == occurrence && origin.first_line == 1)
        }));
    }
    let standalone = compile(
        Input::load(base.join("chapters/example.md")).unwrap(),
        &Options::default(),
    )
    .unwrap();
    assert_eq!(
        standalone.assets[0].path,
        base.join("chapters/images/x.png")
    );
}

#[test]
fn never_falls_back_to_the_shadow_asset() {
    let base = std::env::temp_dir().join(format!("scriptorium-core-root-{}", std::process::id()));
    fs::create_dir_all(base.join("chapters/images")).unwrap();
    fs::create_dir_all(base.join("images")).unwrap();
    let manifest = base.join("scriptorium.yaml");
    fs::write(&manifest, "files: [chapters/a.md]\n").unwrap();
    let chapter = base.join("chapters/a.md");
    fs::write(&chapter, "![Pixel](images/x.png)\n").unwrap();
    let selected = base.join("images/x.png");
    let shadow = base.join("chapters/images/x.png");
    fs::copy(fixture().join("images/x.png"), &selected).unwrap();
    fs::copy(fixture().join("chapters/images/x.png"), &shadow).unwrap();
    let build = || compile(Input::load(&manifest).unwrap(), &Options::default());
    let first = build().unwrap();
    let html = first.html().unwrap();
    assert!(html.contains("src=\"images/x.png\""));
    let chosen = fs::read(&first.assets[0].path).unwrap();
    assert_ne!(chosen, fs::read(&shadow).unwrap());
    assert_eq!(chosen, fs::read(fixture().join("images/x.png")).unwrap());
    fs::copy(fixture().join("images/x.png"), &shadow).unwrap();
    assert_eq!(fs::read(&build().unwrap().assets[0].path).unwrap(), chosen);
    fs::copy(fixture().join("chapters/images/x.png"), &selected).unwrap();
    assert_ne!(fs::read(&build().unwrap().assets[0].path).unwrap(), chosen);
    fs::remove_file(&selected).unwrap();
    assert!(build().unwrap_err().to_string().contains("missing asset"));
    let standalone = compile(Input::load(&chapter).unwrap(), &Options::default()).unwrap();
    assert_eq!(standalone.assets[0].path, shadow);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn compiles_reference_passes_in_publication_order() {
    let source = fixture().with_file_name("references.md");
    let publication = compile(Input::load(source).unwrap(), &Options::default()).unwrap();
    let html = publication.html().unwrap();
    assert!(
        publication.warnings.is_empty(),
        "{:?}",
        publication.warnings
    );
    assert!(html.contains("fnref-2-1") && html.contains("fnref-3-1"));
    assert!(html.contains("id=\"citeref-1-1\" href=\"#cite-1\">1</a>"));
    assert!(html.contains("id=\"citeref-2-2\" href=\"#cite-2\">2</a>"));
    assert!(
        html.contains("id=\"glossref-alloy-2\"") && html.contains("href=\"#glossref-alloy-2\"")
    );
    assert!(html.contains("id=\"tl-launch\"") && html.contains("2020s"));
    assert!(html.contains("<span style=\"white-space:nowrap\"><em>emphasis</em>,</span>"));
    assert!(html.contains("<span style=\"white-space:nowrap\">32%,</span>"));
    assert_eq!(publication.units().len(), 2);
    assert_eq!(publication.units()[0].id.as_deref(), Some("chap-a"));
    assert_eq!(
        publication.blocks[publication.units()[0].blocks[0]]
            .master
            .as_deref(),
        Some("cover")
    );
    assert_eq!(publication.code[0].source, "print(\"sample\")");
    assert_eq!(publication.code[0].export.as_deref(), Some("sample.py"));
    assert!(publication.code[0].run && publication.code[0].continuation);
    assert!(publication.code[0].origin.is_some());
    let screen = compile(
        Input::load(fixture().with_file_name("references.md")).unwrap(),
        &Options {
            screen: true,
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        screen
            .html()
            .unwrap()
            .contains("href=\"#chap-a\">Chapter 1</a>")
    );
}

#[test]
fn emits_fixed_deck_groups() {
    let source = fixture().with_file_name("deck.md");
    let deck = compile(Input::load(source).unwrap(), &Options::default()).unwrap();
    let html = deck.html().unwrap();
    assert_eq!(html.matches("class=\"slide ").count(), 5);
    assert!(html.contains("class=\"slide section\""));
    assert!(html.contains("class=\"slide statement\""));
    assert!(html.contains("class=\"slide-counter\">4 / 5"));
}

#[test]
fn indexes_html_elements_without_indexing_markup_in_text_or_attributes() {
    let base = std::env::temp_dir().join(format!("scriptorium-core-html-{}", std::process::id()));
    fs::create_dir_all(base.join("chapters")).unwrap();
    let chapter = base.join("chapters/content.md");
    let manifest = base.join("scriptorium.yaml");
    fs::write(&manifest, "files: [chapters/content.md]\n").unwrap();
    let build = |path: &std::path::Path| {
        compile(
            Input::load(path).unwrap(),
            &Options {
                screen: true,
                ..Options::default()
            },
        )
    };
    let inert = [
        r##"<script>
const example = '<img src="missing.png"><h1 id="fake-script">Example</h1><a class="ref-chap" href="#real"></a>';
const player = '<audio src="fake.mp3"></audio>';
const comment = '<!-- keep this literal -->';
</script>"##,
        r##"<script>
const example = "<img src=\"missing.png\">";
</script>"##,
        r##"<style>
div::before { content: '<img src="missing.png"><a id="fake-style" href="#fake">'; }
</style>"##,
        r##"<textarea>
<img src="missing.png"><a id="fake-textarea" href="#fake">
</textarea>"##,
        r##"<img alt='test src="missing.png" id="fake-alt" href="#fake"' src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==">"##,
    ];
    for case in inert {
        fs::write(&chapter, format!("{case}\n")).unwrap();
        let publication = build(&chapter).unwrap();
        assert!(publication.html().unwrap().contains(case), "{case}");
        assert!(publication.assets.is_empty(), "{case}");
        assert!(publication.anchors.is_empty(), "{case}");
        assert!(publication.targets.is_empty(), "{case}");
        assert!(publication.references.is_empty(), "{case}");
        assert!(publication.warnings.is_empty(), "{case}");
    }

    fs::write(base.join("demo.js"), "// Local script\n").unwrap();
    fs::copy(fixture().join("images/x.png"), base.join("x&y.png")).unwrap();
    let following = r##"<SCRIPT SRC=demo.js>
</SCRIPT><IMG alt='a > b' src="x&#38;y.png" src=missing.png id=real><a href="#real">Image</a><h1 id=chapter>Chapter</h1>"##;
    let source = format!(
        "{}\n\n```html\n<img src=\"missing.png\" id=\"fake-fence\">\n```\n\n<!-- <img src=\"missing.png\" id=\"fake-comment\"> -->\n\n{following}\n",
        inert.join("\n\n")
    );
    fs::write(&chapter, &source).unwrap();
    let publication = build(&manifest).unwrap();
    let html = publication.html().unwrap();
    for case in inert.into_iter().chain([following]) {
        assert!(html.contains(case), "{case}");
    }
    assert!(html.contains("&lt;") && html.contains("fake-fence"));
    assert!(!html.contains("fake-comment"));
    assert_eq!(
        publication
            .anchors
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["chapter", "real"]
    );
    assert_eq!(publication.targets["chapter"].counters.chapter, 1);
    assert_eq!(publication.targets["real"].text, "a &gt; b");
    let real_block = publication.anchors["real"];
    assert_eq!(publication.references, [(real_block, "real".into())]);
    assert_eq!(
        publication
            .assets
            .iter()
            .map(|asset| asset.url.as_str())
            .collect::<Vec<_>>(),
        ["demo.js", "x&y.png"]
    );
    let line = source[..source.find(following).unwrap()].lines().count() + 1;
    for asset in publication.assets {
        assert_eq!(asset.path, base.join(&asset.url));
        let origin = asset.origin.unwrap();
        assert_eq!(origin.occurrence, 0);
        assert_eq!(origin.first_line, line);
        assert_eq!(publication.input.sources[origin.occurrence].path, chapter);
    }

    fs::write(&chapter, "Intro\n\n<img src=missing.png>\n").unwrap();
    let error = build(&manifest).unwrap_err().to_string();
    assert!(
        error.contains(&format!(
            "{}:3: missing asset \"missing.png\"",
            chapter.display()
        )),
        "{error}"
    );
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn raw_html_block_closers_are_case_insensitive_and_preserve_source() {
    let base = std::env::temp_dir().join(format!(
        "scriptorium-core-html-close-{}",
        std::process::id()
    ));
    fs::create_dir_all(&base).unwrap();
    let path = base.join("document.md");
    fs::copy(fixture().join("images/x.png"), base.join("image.png")).unwrap();
    let cases = [
        ("SCRIPT", "SCRIPT", "const value = '</STYLE>';"),
        ("script", "sCrIpT", "const value = '</SCRIPT-extra>';"),
        ("SCRIPT", "script", "const value = '<img src=missing.png>';"),
        ("style", "STYLE", "p::before { content: '</SCRIPT>'; }"),
        ("textarea", "TextArea", "<img src=missing.png>"),
        ("pre", "PRE", "literal text"),
    ];
    for (open, close, body) in cases {
        let raw = format!("<{open}>\n{body}\n</{close}><img src=image.png id=real>");
        let source = format!(
            "::: toc\n:::\n\n```html\n</SCRIPT>\n```\n\n<!--\n<SCRIPT>\n</SCRIPT>\n# Hidden\n-->\n\n{raw}\n\n# Chapter\n\nA `</STYLE>` sample and [image](#real).\n"
        );
        fs::write(&path, &source).unwrap();
        let publication = compile(Input::load(&path).unwrap(), &Options::default()).unwrap();
        let html = publication.html().unwrap();
        assert!(html.contains(&raw), "{close}");
        assert_eq!(publication.code[0].source, "</SCRIPT>");
        assert!(html.contains("<code>&lt;/STYLE&gt;</code>"));
        assert!(!html.contains("Hidden"));
        assert!(html.contains("<h1 id=\"chapter\">Chapter</h1>"), "{close}");
        assert!(html.contains("href=\"#chapter\""), "{close}");
        assert!(html.contains("href=\"#real\""), "{close}");
        assert_eq!(publication.assets.len(), 1);
        assert_eq!(publication.assets[0].path, base.join("image.png"));
        let heading = &publication.blocks[publication.anchors["chapter"]];
        let heading_line = source[..source.find("# Chapter").unwrap()].lines().count() + 1;
        assert_eq!(heading.origin.as_ref().unwrap().first_line, heading_line);
        assert_eq!(
            publication.assets[0].origin.as_ref().unwrap().first_line,
            heading_line - 4
        );
    }

    fs::write(&path, "<script>\n</SCRIPT-extra>\n\n# Still raw\n").unwrap();
    let publication = compile(Input::load(&path).unwrap(), &Options::default()).unwrap();
    assert!(publication.anchors.is_empty());
    assert!(publication.html().unwrap().contains("# Still raw"));

    fs::write(
        &path,
        "<script>\n</SCRIPT><img src=missing.png>\n\n# Chapter\n",
    )
    .unwrap();
    let error = compile(Input::load(&path).unwrap(), &Options::default()).unwrap_err();
    assert!(error.to_string().contains("missing asset \"missing.png\""));
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn raw_html_protects_literal_directives_at_component_boundaries() {
    let base = std::env::temp_dir().join(format!(
        "scriptorium-core-raw-directives-{}",
        std::process::id()
    ));
    fs::create_dir_all(&base).unwrap();
    let path = base.join("document.md");
    let cases = [
        ("script", "ScRiPt", "const value = `before", "after`;"),
        ("style", "STYLE", "/* before", "after */"),
        ("textarea", "TextArea", "before", "after"),
        ("pre", "PRE", "before", "after"),
    ];
    for (open, close, before, after) in cases {
        let raw = format!(
            "<{open}>\n{before}\n</wrong>\n\n::: callout\nliteral\n:::\n\\newpage\n```\n{after}\n</{close}>\n"
        );
        let source = format!(
            "::: toc\n:::\n\n{raw}::: callout\nOutside\n:::\n\\newpage\n:::: group\n::::: group\n{raw}:::::\n::: callout\nNested\n:::\n::::\n\n# Following\n\n[Jump](#following)\n"
        );
        fs::write(&path, &source).unwrap();
        let publication = compile(Input::load(&path).unwrap(), &Options::default()).unwrap();
        let html = publication.html().unwrap();
        assert_eq!(html.matches(&raw).count(), 2, "{open}");
        assert_eq!(html.matches("class=\"callout ").count(), 2, "{open}");
        assert!(html.contains(">Outside</div>") && html.contains(">Nested</div>"));
        assert_eq!(html.matches("class=\"pagebreak\"").count(), 1, "{open}");
        assert!(publication.code.is_empty(), "{open}");
        assert!(html.contains("<h1 id=\"following\">Following</h1>"));
        assert_eq!(html.matches("href=\"#following\"").count(), 2);
        let source_line = |offset| {
            source.as_bytes()[..offset]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1
        };
        let origins: Vec<_> = publication
            .blocks
            .iter()
            .filter(|block| block.html.contains(&raw))
            .map(|block| block.origin.as_ref().unwrap())
            .collect();
        assert_eq!(origins.len(), 2, "{open}");
        for (origin, (offset, _)) in origins.into_iter().zip(source.match_indices(&raw)) {
            assert_eq!(publication.input.sources[origin.occurrence].path, path);
            assert_eq!(origin.occurrence, 0);
            assert_eq!(origin.first_line, source_line(offset));
            assert_eq!(origin.last_line, source_line(offset + raw.len() - 1));
        }
        let heading = &publication.blocks[publication.anchors["following"]];
        assert_eq!(
            heading.origin.as_ref().unwrap().first_line,
            source_line(source.find("# Following").unwrap()),
        );
    }
    fs::remove_dir_all(base).unwrap();
}
