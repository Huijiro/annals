//! The links of a Markdown file: reading them, and pointing the relative ones somewhere that
//! still works once the file's body lives in a Store.

use std::collections::BTreeSet;
use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::super::types::RewrittenLink;

fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
}

pub(super) fn parser(text: &str) -> Parser<'_> {
    Parser::new_ext(text, options())
}

/// A link as it stands in a text.
#[derive(Debug)]
pub(super) struct Link {
    /// Where the whole link is.
    pub range: Range<usize>,
    pub destination: String,
}

/// Where the links of a text are written, and what must be edited to change them.
struct Scan {
    links: Vec<Link>,
    /// The spans of the destinations that may be rewritten, with what they say.
    destinations: Vec<(Range<usize>, String)>,
}

fn scan(text: &str) -> Scan {
    let mut links = Vec::new();
    let mut destinations = Vec::new();
    let mut by_link: BTreeSet<String> = BTreeSet::new();
    let mut by_image: BTreeSet<String> = BTreeSet::new();
    // The open links, each with how far its text reaches.
    let mut open: Vec<(Range<usize>, String, bool, usize)> = Vec::new();
    let mut events = parser(text).into_offset_iter();
    for (event, range) in events.by_ref() {
        match event {
            Event::Start(Tag::Link {
                dest_url,
                id,
                link_type,
                ..
            }) => {
                let inline = matches!(link_type, pulldown_cmark::LinkType::Inline);
                if !inline {
                    by_link.insert(id.to_string());
                }
                let start = range.start + 1;
                open.push((range, dest_url.into_string(), inline, start));
                continue;
            }
            Event::Start(Tag::Image { ref id, .. }) => {
                by_image.insert(id.to_string());
            }
            Event::End(TagEnd::Link) => {
                if let Some((range, destination, inline, text_end)) = open.pop() {
                    if inline && let Some(span) = after(text, text_end..range.end, "](") {
                        destinations.push((span, destination.clone()));
                    }
                    links.push(Link { range, destination });
                }
                continue;
            }
            _ => {}
        }
        if let Some(link) = open.last_mut() {
            link.3 = link.3.max(range.end);
        }
    }
    let definitions = events.reference_definitions();
    for label in by_link.difference(&by_image) {
        if let Some(definition) = definitions.get(label)
            && let Some(span) = after(text, definition.span.clone(), "]:")
        {
            destinations.push((span, definition.dest.to_string()));
        }
    }
    destinations.sort_by_key(|(span, _)| span.start);
    destinations.dedup_by_key(|(span, _)| span.start);
    Scan {
        links,
        destinations,
    }
}

/// The span of the destination that follows `marker` within `range`, angle brackets included.
fn after(text: &str, range: Range<usize>, marker: &str) -> Option<Range<usize>> {
    let within = text.get(range.clone())?;
    let mut start = range.start + within.find(marker)? + marker.len();
    start += text[start..range.end].len() - text[start..range.end].trim_start().len();
    let rest = &text[start..range.end];
    let mut escaped = false;
    let mut depth = 0_u32;
    let bracketed = rest.starts_with('<');
    for (at, c) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '>' if bracketed => return Some(start..start + at + 1),
            _ if bracketed => {}
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            ')' => return Some(start..start + at),
            c if c.is_whitespace() => return Some(start..start + at),
            _ => {}
        }
    }
    (!bracketed && !rest.is_empty()).then_some(start..range.end)
}

pub(super) fn links(text: &str) -> Vec<Link> {
    scan(text).links
}

/// A relative link, resolved against the file it is written in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    /// Relative to the repository root; empty for the root itself.
    pub path: String,
    pub fragment: Option<String>,
    /// Written with a trailing `/`.
    pub directory: bool,
}

/// What a destination points at in the repository. `None` for URLs, anchors within the page,
/// and anything that leaves the repository.
pub(super) fn target(source: &str, destination: &str) -> Option<Target> {
    let (written, fragment) = match destination.split_once('#') {
        Some((written, fragment)) => (written, Some(fragment.to_owned())),
        None => (destination, None),
    };
    if written.is_empty()
        || written.starts_with("//")
        || written.contains('?')
        || has_scheme(written)
    {
        return None;
    }
    let written = percent_decoded(written)?;
    let mut segments: Vec<&str> = if written.starts_with('/') {
        Vec::new()
    } else {
        let mut segments: Vec<&str> = source.split('/').collect();
        segments.pop();
        segments
    };
    for segment in written.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    Some(Target {
        path: segments.join("/"),
        fragment,
        directory: written.ends_with('/'),
    })
}

fn has_scheme(destination: &str) -> bool {
    destination.split_once(':').is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}

fn percent_decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let decoded = match (first, tail) {
            (b'%', [high, low, ..]) => hex(*high).zip(hex(*low)),
            _ => None,
        };
        match decoded {
            Some((high, low)) => {
                bytes.push(high * 16 + low);
                rest = &tail[2..];
            }
            None => {
                bytes.push(first);
                rest = tail;
            }
        }
    }
    String::from_utf8(bytes).ok()
}

fn hex(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

/// `body` with every destination that `replacement` has an answer for changed to it.
pub(super) fn rewrite<E>(
    body: &str,
    mut replacement: impl FnMut(&str) -> Result<Option<String>, E>,
) -> Result<(String, Vec<RewrittenLink>), E> {
    let mut rewritten = String::with_capacity(body.len());
    let mut changed = Vec::new();
    let mut copied = 0;
    for (span, destination) in scan(body).destinations {
        if span.start < copied {
            continue;
        }
        let Some(to) = replacement(&destination)? else {
            continue;
        };
        rewritten.push_str(&body[copied..span.start]);
        if to.contains(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>')) {
            rewritten.push('<');
            rewritten.push_str(&to.replace('<', "\\<").replace('>', "\\>"));
            rewritten.push('>');
        } else {
            rewritten.push_str(&to);
        }
        copied = span.end;
        changed.push(RewrittenLink {
            from: destination,
            to,
        });
    }
    rewritten.push_str(&body[copied..]);
    Ok((rewritten, changed))
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    fn marked(body: &str) -> String {
        let rewritten: Result<_, Infallible> = rewrite(body, |destination| {
            Ok((!destination.starts_with("http")).then(|| format!("NEW:{destination}")))
        });
        match rewritten {
            Ok((body, _)) => body,
            Err(never) => match never {},
        }
    }

    #[test]
    fn only_destinations_of_links_change() {
        let body = "[a](x.md) [![i](i.png)](y.md \"T\") [](z) [w](<a b.md>) [u](p_(1).md)\n\
                    ![img](pic.png) `[c](code.md)` [h](https://example.test/)\n\n\
                    ```\n[f](fenced.md)\n```\n";
        assert_eq!(
            marked(body),
            "[a](NEW:x.md) [![i](i.png)](NEW:y.md \"T\") [](NEW:z) [w](<NEW:a b.md>) \
             [u](<NEW:p_(1).md>)\n![img](pic.png) `[c](code.md)` [h](https://example.test/)\n\n\
             ```\n[f](fenced.md)\n```\n"
        );
    }

    #[test]
    fn reference_definitions_change_unless_an_image_uses_them() {
        let body = "[one] [two][Two] ![shot]\n\n[one]: one.md\n[two]: <two.md> 'Title'\n\
                    [shot]: shot.png\n[unused]: unused.md\n";
        assert_eq!(
            marked(body),
            "[one] [two][Two] ![shot]\n\n[one]: NEW:one.md\n[two]: NEW:two.md 'Title'\n\
             [shot]: shot.png\n[unused]: unused.md\n"
        );
    }

    #[test]
    fn targets_are_resolved_against_the_file() {
        let found = |destination| target("docs/adr/0001-a.md", destination).map(|found| found.path);
        assert_eq!(found("0002-b.md"), Some("docs/adr/0002-b.md".to_owned()));
        assert_eq!(
            found("../../src/a%20b.rs#L1"),
            Some("src/a b.rs".to_owned())
        );
        assert_eq!(found("/README.md"), Some("README.md".to_owned()));
        assert_eq!(found("../.."), Some(String::new()));
        for left in [
            "../../../out.md",
            "#here",
            "https://x.test",
            "mailto:a@x.test",
            "repo:src",
        ] {
            assert_eq!(found(left), None, "{left}");
        }
    }
}
