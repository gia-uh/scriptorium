use crate::{Block, escape, html};
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};

static PLAYER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(<figure class="audio"(?: id="([^"]*)")?>)?<audio\b([^>]*)></audio>"#).unwrap()
});
static SRC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\bsrc="([^"]*)""#).unwrap());
static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\btitle="([^"]*)""#).unwrap());

pub(crate) fn link_audio(blocks: &mut [Block], base: &str) {
    let mut pages = BTreeSet::from(["index".to_owned()]);
    let mut page = "index".to_owned();
    for block in blocks {
        if let Some(heading) = block.heading.as_ref().filter(|h| h.level == 1) {
            page.clone_from(&heading.id);
            let mut n = 2;
            while !pages.insert(page.clone()) {
                page = format!("{}-{n}", heading.id);
                n += 1;
            }
        }
        if !PLAYER.is_match(&block.html) {
            continue;
        }
        let audio_tags = html::tag_starts(&block.html, b"audio");
        let html = PLAYER.replace_all(&block.html, |c: &regex::Captures| {
            let attributes = c.get(3).unwrap();
            if !audio_tags.contains(&(attributes.start() - "<audio".len())) {
                return c[0].to_owned();
            }
            let Some(source) = SRC.captures(&c[3]) else { return c[0].to_owned(); };
            let source = source[1].split(['?', '#']).next().unwrap_or("");
            let file = source.rsplit('/').next().unwrap_or("");
            let title = TITLE.captures(&c[3]).and_then(|title| title.get(1)).map_or("", |v| v.as_str());
            let figure = c.get(1).is_some();
            let tag = if figure { "p" } else { "span" };
            let title = if figure { "" } else { title };
            let player = &c[0];
            if base.is_empty() {
                format!("{player}<{tag} class=\"audio-print\" data-file=\"{file}\">{title}</{tag}>")
            } else {
                let fragment = c.get(2).map_or_else(String::new, |id| format!("#{}", id.as_str()));
                let url = escape(&format!("{}/{page}.html", base.trim_end_matches('/')));
                format!("{player}<{tag} class=\"audio-print\">{title}<a href=\"{url}{fragment}\" data-file=\"{file}\"></a></{tag}>")
            }
        });
        block.html = html.into_owned();
    }
}
