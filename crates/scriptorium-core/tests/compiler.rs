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
        assert_eq!(
            origin.first_line,
            line + usize::from(asset.url == "x&y.png")
        );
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
            heading_line - 2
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

#[test]
fn emits_authored_deck_contents() {
    let path = std::env::temp_dir().join(format!("scriptorium-agenda-{}.md", std::process::id()));
    for (toc, second, total) in [(true, false, 4), (true, true, 6), (false, false, 3)] {
        let agenda = if toc {
            "::: toc {title=Agenda}\n:::\n\n"
        } else {
            ""
        };
        let more = if second {
            "\n# Closing remarks\n\n## Questions\n\nMore.\n"
        } else {
            ""
        };
        fs::write(&path, format!(
            "---\ntitle: Workshop\ntheme: deck\n---\n\n{agenda}# Opening remarks\n\n## Exercise\n\nText.\n{more}"
        )).unwrap();
        let publication = compile(Input::load(&path).unwrap(), &Options::default()).unwrap();
        let html = publication.html().unwrap();
        let slides: Vec<_> = html.split("<div class=\"slide ").skip(1).collect();
        assert_eq!(slides.len(), total);
        assert!(slides[0].starts_with("title\""));
        assert!(!slides[0].contains("slide-counter"));
        for (index, slide) in slides.iter().enumerate().skip(1) {
            assert!(slide.contains(&format!("class=\"slide-counter\">{} / {total}", index + 1)));
        }
        if toc {
            assert!(slides[1].contains("class=\"toc-h\">Agenda"));
            assert!(slides[1].contains("href=\"#opening-remarks\""));
            assert!(slides[1].contains("data-ref=\"#opening-remarks\" data-slide>3</span>"));
            assert!(slides[2].contains("id=\"opening-remarks\""));
            assert!(!slides[1].contains("href=\"#exercise\""));
            assert_eq!(
                slides[1].matches("class=\"toc-entry ").count(),
                if second { 2 } else { 1 }
            );
            if second {
                assert!(slides[1].contains("data-ref=\"#closing-remarks\" data-slide>5</span>"));
                assert!(slides[4].contains("id=\"closing-remarks\""));
            }
        } else {
            assert!(!html.contains("class=\"toc-entry "));
        }
    }
    fs::remove_file(path).unwrap();
}

#[test]
fn indexes_asset_mentions_at_their_source_lines() {
    let base =
        std::env::temp_dir().join(format!("scriptorium-asset-origin-{}", std::process::id()));
    fs::create_dir_all(base.join("chapters")).unwrap();
    let chapter = base.join("chapters/lesson.md");
    let manifest = base.join("scriptorium.yaml");
    fs::write(&manifest, "files: [intro.md, chapters/lesson.md]\nglossary: {item: {term: Item, definition: A description}}\n").unwrap();
    fs::write(base.join("intro.md"), "# Introduction\n").unwrap();
    fs::write(base.join("present.png"), "").unwrap();
    fs::write(base.join("chapters/absent.png"), "").unwrap();
    let cases = [
        (
            "Text <script>\nconst value = '<img src=absent.png>';\n</script> and\n<img src=absent.png> here.",
            8,
        ),
        ("[<img\nsrc=absent.png>]{~item}", 6),
        ("<div>\nText\n<img src=\"absent.png\">\n</div>", 7),
        ("Text\nmore text\n![Image](absent.png)", 7),
        ("<img src=\"absent.png\">", 5),
        (
            "<div>\n<img src=\"present.png\">\nText\n<img src=\"absent.png\">\n</div>",
            8,
        ),
        (
            "<div>\nText\n<video poster=\"absent.png\"></video>\n</div>",
            7,
        ),
        (
            "<div>\nText\n<object data=\"absent.png\"></object>\n</div>",
            7,
        ),
        ("::: panel\nText\n![Image](absent.png)\n:::", 7),
        ("Text\nand <img src=\"absent.png\">", 6),
        ("Text[^note].\n\n[^note]: ![Image](absent.png)", 7),
    ];
    let build = || compile(Input::load(&manifest).unwrap(), &Options::default());
    for (body, line) in cases {
        fs::write(&chapter, format!("---\ntitle: Lesson\n---\n\n{body}\n")).unwrap();
        let expected = format!("{}:{line}: missing asset", chapter.display());
        let error = build().unwrap_err().to_string();
        assert!(error.starts_with(&expected), "{error}");
        let selected = base.join("absent.png");
        fs::write(&selected, "").unwrap();
        let publication = build().unwrap();
        let asset = publication
            .assets
            .iter()
            .find(|asset| asset.path == selected)
            .unwrap();
        let origin = asset.origin.as_ref().unwrap();
        assert_eq!(
            (origin.occurrence, origin.first_line, origin.last_line),
            (1, line, line)
        );
        fs::remove_file(selected).unwrap();
    }
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn indexes_publication_order_and_cross_file_navigation() {
    let base = std::env::temp_dir().join(format!("scriptorium-publication-{}", std::process::id()));
    fs::create_dir_all(&base).unwrap();
    let manifest = base.join("scriptorium.yaml");
    fs::write(&manifest, "theme: book\nfiles: [start.md, end.md]\nfootnotes: chapter\nbibliography: {body: Body reference, note: Note reference}\nglossary: {alloy: {term: Alloy, definition: A definition}}\n").unwrap();
    let first = base.join("start.md");
    let start = "# Start {#chap-start}\n\n## Method {#sec-start}\n\nSee @chap-end and @sec-end. Body [@body] [~alloy] with note[^key].\n";
    fs::write(&first, start).unwrap();
    fs::write(base.join("end.md"), "# End {#chap-end}\n\n## Method {#sec-end}\n\nSee @chap-start and @sec-start. Body [@body] [~alloy] with note[^key].\n\n[^key]: Note [@note] [~alloy].\n").unwrap();
    let options = Options {
        screen: true,
        ..Options::default()
    };
    let build = || compile(Input::load(&manifest).unwrap(), &options).unwrap();
    let check = |publication: &scriptorium_core::Publication| {
        let html = publication.html().unwrap();
        let ordered = [
            "chap-start",
            "sec-start",
            "citeref-1-1",
            "glossref-alloy-1",
            "fnref-1-1",
            "fn-1-1",
            "citeref-2-1",
            "glossref-alloy-2",
            "chap-end",
            "sec-end",
            "citeref-1-2",
            "glossref-alloy-3",
            "fnref-2-1",
            "fn-2-1",
            "citeref-2-2",
            "glossref-alloy-4",
            "cite-1",
            "cite-2",
            "gloss-alloy",
        ];
        ordered
            .iter()
            .try_fold(0, |after, id| {
                let at = html[after..].find(&format!("id=\"{id}\""))?;
                Some(after + at)
            })
            .is_some()
            && [
                "chap-start",
                "sec-start",
                "chap-end",
                "sec-end",
                "fn-1-1",
                "fn-2-1",
                "fnref-1-1",
                "fnref-2-1",
                "cite-1",
                "cite-2",
                "citeref-2-2",
                "gloss-alloy",
                "glossref-alloy-4",
            ]
            .iter()
            .all(|id| {
                publication.anchors.contains_key(*id)
                    && publication
                        .references
                        .iter()
                        .any(|(_, target)| target == id)
            })
            && [
                "href=\"#chap-end\">Chapter 2</a>",
                "href=\"#chap-start\">Chapter 1</a>",
                "href=\"#sec-end\">§2.1</a>",
                "href=\"#sec-start\">§1.1</a>",
            ]
            .iter()
            .all(|link| html.contains(link))
    };
    let publication = build();
    assert!(
        check(&publication),
        "{}",
        publication
            .blocks
            .iter()
            .map(|b| b.html.as_str())
            .collect::<String>()
    );
    assert_eq!(
        publication
            .units()
            .iter()
            .filter_map(|unit| unit.id.as_deref())
            .collect::<Vec<_>>(),
        ["chap-start", "chap-end"]
    );
    for (id, chapter) in [("sec-start", 1), ("sec-end", 2)] {
        let target = &publication.targets[id];
        assert_eq!(
            (target.counters.chapter, target.counters.section),
            (chapter, 1)
        );
    }
    fs::write(&first, start.replace("@chap-end", "@chap-unknown")).unwrap();
    let mutated = build();
    assert!(!check(&mutated));
    assert!(
        mutated
            .warnings
            .iter()
            .any(|warning| warning.contains("unresolved reference @chap-unknown"))
    );
    fs::remove_dir_all(base).unwrap();
}

fn compile_markdown(name: &str, source: &str) -> String {
    let dir = std::env::temp_dir().join(format!("scriptorium-math-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("document.md");
    fs::write(&path, source).unwrap();
    let input = Input::load(&path).unwrap();
    let publication = compile(input, &Options::default()).unwrap();
    let html = publication.html().unwrap();
    let _ = fs::remove_dir_all(&dir);
    html
}

#[test]
fn math_allows_whitespace_at_inline_delimiters() {
    let html = compile_markdown(
        "inline-space",
        "Inline $x_1 = $ false and $ x_2$ true and $x_3$.\n",
    );
    assert_eq!(html.matches("<svg").count(), 3, "{html}");
    assert!(!html.contains("$x_1"), "{html}");
    assert!(!html.contains("$ x_2"), "{html}");
    assert!(!html.contains("class=\"math-err\""), "{html}");
}

#[test]
fn math_display_blocks_survive_list_markers_and_paragraphs() {
    let html = compile_markdown(
        "display-list",
        "Text $$d = e\n  - f$$ end.\n\n$$\na = b\n  + c\n$$\n\n- normal item\n- second item\n",
    );
    assert_eq!(html.matches("class=\"math-display\"").count(), 2, "{html}");
    assert_eq!(html.matches("<svg").count(), 2, "{html}");
    assert!(!html.contains("$$"), "{html}");
    assert!(html.contains("Text") && html.contains("end."), "{html}");
    assert!(html.contains("<li>normal item</li>"), "{html}");
    assert!(html.contains("<li>second item</li>"), "{html}");
    assert!(!html.contains("<li>f"), "{html}");
    assert!(!html.contains("<li>c"), "{html}");
}

#[test]
fn math_preserves_escaped_currency_malformed_code_and_lists() {
    let html = compile_markdown(
        "adverse",
        r#"Price \$5 and \$x\$ literal.

Price $5 and $10 today. Range $5-$10.

Money $$ maybe and unclosed $foo.

Unclosed $foo bar.

Text $$ not closed and $x$ math.

Code `$x_1 = $` and `$$inside$$`.

```text
$x_1 = $
$$x$$
```

- normal item
"#,
    );
    assert_eq!(html.matches("<svg").count(), 1, "{html}");
    assert!(!html.contains("class=\"math-display\""), "{html}");
    assert!(!html.contains("class=\"math-err\""), "{html}");
    assert!(html.contains("Price $5 and $x$ literal."), "{html}");
    assert!(
        html.contains("Price $5 and $10 today. Range $5-$10."),
        "{html}"
    );
    assert!(html.contains("Money $$ maybe and unclosed $foo."), "{html}");
    assert!(html.contains("Unclosed $foo bar."), "{html}");
    assert!(html.contains("Text $$ not closed and"), "{html}");
    assert_eq!(html.matches("<svg").count(), 1, "{html}");
    assert!(html.contains("<code>$x_1 = $</code>"), "{html}");
    assert!(
        html.contains("$x_1 = $") && html.contains("$$x$$"),
        "{html}"
    );
    assert!(html.contains("<li>normal item</li>"), "{html}");
}

#[test]
fn math_preserves_dollar_destinations_and_label_formulas() {
    let html = compile_markdown(
        "link-dollars",
        r##"[Pay here](https://example.test/pay?price=$5)

[See $x_1$](https://example.test/pay?price=$5)

[Plain](https://example.test/pay?price=5)

[Link math $x^2$](https://example.test/docs) and [two $a$ $b$](https://example.test/a?x=$5&y=$6)

[Ref pay][pay] and [Price $5 label](https://example.test/pay?price=$5 "title $5")

[pay]: https://example.test/pay?price=$5

Price $9 and $10 today, escaped \$5 and \$x\$ literal.

Unclosed $foo bar.

Money $$ maybe and unclosed.

- [List pay](https://example.test/pay?price=$5) with $y^2$
- [List price $5](https://example.test/pay?price=$5)

| Item | Link |
| --- | --- |
| math $z_1$ | [Table pay](https://example.test/pay?price=$5) |

Code `[Code](https://example.test/pay?price=$5)` and `$x_1$`.

```text
[Fenced](https://example.test/pay?price=$5)
$x_1$
```

<https://example.test/pay?price=$5>
"##,
    );
    assert_eq!(
        html.matches("href=\"https://example.test/pay?price=$5\"")
            .count(),
        8,
        "{html}"
    );
    assert!(
        html.contains("<a href=\"https://example.test/pay?price=$5\">Pay here</a>"),
        "{html}"
    );
    assert!(
        html.contains("<a href=\"https://example.test/pay?price=5\">Plain</a>"),
        "{html}"
    );
    assert!(html.contains(">See <svg"), "{html}");
    assert!(
        html.contains("href=\"https://example.test/a?x=$5&amp;y=$6\""),
        "{html}"
    );
    assert!(
        html.contains("href=\"https://example.test/pay?price=$5\" title=\"title $5\""),
        "{html}"
    );
    assert!(html.contains(">List pay</a>"), "{html}");
    assert!(html.contains(">List price $5</a>"), "{html}");
    assert!(html.contains(">Table pay</a>"), "{html}");
    assert!(
        html.contains("<code>[Code](https://example.test/pay?price=$5)</code>"),
        "{html}"
    );
    assert!(
        html.contains("Price $9 and $10 today, escaped $5 and $x$ literal."),
        "{html}"
    );
    assert!(html.contains("Unclosed $foo bar."), "{html}");
    assert!(html.contains("Money $$ maybe and unclosed."), "{html}");
    assert!(!html.contains("[Pay here]("), "{html}");
    assert!(html.contains("$x_1$"), "{html}");
    assert!(
        html.contains("[Fenced](https://example.test/pay?price=$5)\n$x_1$"),
        "{html}"
    );
    assert_eq!(html.matches("<svg").count(), 6, "{html}");
    assert!(!html.contains("class=\"math-err\""), "{html}");
}

#[test]
fn math_renders_valid_formulas_tags_and_links() {
    let html = compile_markdown(
        "valid",
        r#"Inline $x^2 + y^2$ and $\text{arr}_\text{tom}(c)$ in [a link](https://example.test/path).

$$
\begin{aligned}
x &= 2 \\
y &= 3
\end{aligned}\tag{1}
$$

$$c_{k'} = c_k \tag{$*$}$$

Escaped \\$x$ math after slashes.
"#,
    );
    assert_eq!(html.matches("class=\"math-display\"").count(), 2, "{html}");
    assert_eq!(html.matches("<svg").count(), 5, "{html}");
    assert!(html.contains("data-labels=\"true\""), "{html}");
    assert!(
        html.contains("href=\"https://example.test/path\""),
        "{html}"
    );
    assert!(html.contains("Escaped \\"), "{html}");
    assert!(!html.contains("class=\"math-err\""), "{html}");
}

#[test]
fn highlighted_code_preserves_line_breaks() {
    let source = "```python\nx = 1\n# comment\nfor i in [1]:\n    # inner\n    print(i)\n```\n";
    let html = compile_markdown("highlight-lines", source);
    let marker = "<pre class=\"hl\"><code>";
    let start = html.find(marker).unwrap() + marker.len();
    let end = start + html[start..].find("</code></pre>").unwrap();
    let mut text = String::new();
    let mut tag = false;
    for ch in html[start..end].chars() {
        match ch {
            '<' => tag = true,
            '>' => tag = false,
            _ if !tag => text.push(ch),
            _ => {}
        }
    }
    assert_eq!(
        text,
        "x = 1\n# comment\nfor i in [1]:\n    # inner\n    print(i)\n"
    );
}

#[test]
fn math_unescapes_table_pipes_only_inside_tables() {
    let html = compile_markdown(
        "table-pipe",
        r#"Outside norm $\|x\|$ keeps double bars.

| Op | Time |
| --- | --- |
| ins | $O(\|k\|)$ |
"#,
    );
    assert!(html.contains("\\|x\\|"), "{html}");
    assert!(html.contains("O(|k|)"), "{html}");
    assert!(!html.contains("O(\\|k\\|)"), "{html}");
}
