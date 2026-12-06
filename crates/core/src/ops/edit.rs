//! Targeted edits of a body, so that a caller need not send the whole of it back.

use std::ops::Range;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::types::Edit;
use super::{OpsError, Result};

/// Applies the edits in order. Nothing is returned unless all of them hold.
pub(super) fn apply(body: &str, edits: &[Edit]) -> Result<String> {
    edits
        .iter()
        .zip(1..)
        .try_fold(body.to_owned(), |body, (edit, number)| match edit {
            Edit::Replace {
                find,
                replace,
                expected_count,
            } => {
                if find.is_empty() {
                    return Err(OpsError::InvalidInput(format!(
                        "edit {number}: `find` is empty. Give the text to replace"
                    )));
                }
                let found = body.matches(find.as_str()).count();
                if found != *expected_count {
                    return Err(OpsError::EditCount {
                        number,
                        find: find.clone(),
                        expected: *expected_count,
                        found,
                    });
                }
                Ok(body.replace(find.as_str(), replace))
            }
            Edit::ReplaceSection { heading, content } => replace_section(&body, heading, content)
                .map_err(|reason| OpsError::Section { number, reason }),
        })
}

struct Heading {
    level: HeadingLevel,
    text: String,
    /// The whole heading, with its line ending.
    span: Range<usize>,
}

impl Heading {
    fn marked(&self) -> String {
        let marks = match self.level {
            HeadingLevel::H1 => "#",
            HeadingLevel::H2 => "##",
            HeadingLevel::H3 => "###",
            HeadingLevel::H4 => "####",
            HeadingLevel::H5 => "#####",
            HeadingLevel::H6 => "######",
        };
        format!("{marks} {}", self.text)
    }
}

/// The headings that divide a document into sections, which leaves out any inside a quote or
/// a list.
fn headings(body: &str) -> Vec<Heading> {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let mut headings = Vec::new();
    let mut open: Option<Heading> = None;
    let mut depth = 0_usize;
    for (event, span) in Parser::new_ext(body, options).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) if depth == 0 => {
                open = Some(Heading {
                    level,
                    text: String::new(),
                    span,
                });
            }
            Event::End(TagEnd::Heading(_)) => headings.extend(open.take()),
            Event::Start(Tag::BlockQuote(_) | Tag::List(_) | Tag::FootnoteDefinition(_)) => {
                depth += 1;
            }
            Event::End(TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::FootnoteDefinition) => {
                depth = depth.saturating_sub(1);
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some(heading) = &mut open {
                    heading.text.push_str(&text);
                }
            }
            _ => {}
        }
    }
    headings
}

fn replace_section(body: &str, wanted: &str, content: &str) -> std::result::Result<String, String> {
    let wanted = wanted.trim();
    let marks = wanted.len() - wanted.trim_start_matches('#').len();
    let title = wanted[marks..].trim();
    let headings = headings(body);
    let matching: Vec<usize> = headings
        .iter()
        .enumerate()
        .filter(|(_, heading)| {
            heading.text.trim() == title
                && (marks == 0 || HeadingLevel::try_from(marks) == Ok(heading.level))
        })
        .map(|(index, _)| index)
        .collect();
    let list = || {
        headings
            .iter()
            .map(|heading| format!("{:?}", heading.marked()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let [index] = matching.as_slice() else {
        return Err(match (matching.len(), headings.is_empty()) {
            (0, true) => format!("there is no heading {wanted:?}: the body has no headings"),
            (0, false) => format!(
                "there is no heading {wanted:?}. The headings are {}",
                list()
            ),
            (count, _) => format!(
                "{count} headings match {wanted:?}. Name the level with '#' marks, or use a \
                 replace edit. The headings are {}",
                list()
            ),
        });
    };
    let heading = &headings[*index];
    let end = headings[index + 1..]
        .iter()
        .find(|next| next.level <= heading.level)
        .map_or(body.len(), |next| next.span.start);

    let mut result = body[..heading.span.end].to_owned();
    if !result.ends_with('\n') {
        result.push('\n');
    }
    let content = content.trim_matches(['\n', '\r']);
    if !content.is_empty() {
        result.push('\n');
        result.push_str(content);
        result.push('\n');
    }
    if end < body.len() {
        result.push('\n');
        result.push_str(&body[end..]);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "# Title\n\nIntro.\n\n## Decision\n\nOld.\n\n### Detail\n\nDeep.\n\n\
                        ## Other\n\n```\n## Decision\n```\n\n> ## Decision\n\nTail.\n";

    fn section(heading: &str, content: &str) -> Edit {
        Edit::ReplaceSection {
            heading: heading.to_owned(),
            content: content.to_owned(),
        }
    }

    fn replace(find: &str, with: &str, expected_count: usize) -> Edit {
        Edit::Replace {
            find: find.to_owned(),
            replace: with.to_owned(),
            expected_count,
        }
    }

    #[test]
    fn a_section_runs_to_the_next_heading_of_its_level_or_higher() {
        let edited = apply(BODY, &[section("Decision", "New.\n")]).unwrap();
        assert_eq!(
            edited,
            "# Title\n\nIntro.\n\n## Decision\n\nNew.\n\n## Other\n\n```\n## Decision\n```\n\n\
             > ## Decision\n\nTail.\n"
        );
        let last = apply(BODY, &[section("## Other", "")]).unwrap();
        assert!(last.ends_with("Deep.\n\n## Other\n"), "{last:?}");
        let setext = apply("One\n---\nold", &[section("One", "new")]).unwrap();
        assert_eq!(setext, "One\n---\n\nnew\n");
        let bare = apply("## End", &[section("End", "new")]).unwrap();
        assert_eq!(bare, "## End\n\nnew\n");
    }

    #[test]
    fn a_heading_must_name_one_section() {
        for (body, heading) in [
            (BODY, "Nothing"),
            (BODY, "# Decision"),
            ("## A\n## A\n", "A"),
        ] {
            assert!(
                matches!(
                    apply(body, &[section(heading, "x")]),
                    Err(OpsError::Section { number: 1, .. })
                ),
                "{heading}"
            );
        }
    }

    #[test]
    fn replacements_apply_in_order_and_check_their_counts() {
        let edited = apply("a a b", &[replace("a", "b", 2), replace("b", "c", 3)]).unwrap();
        assert_eq!(edited, "c c c");
        assert!(matches!(
            apply("a a", &[replace("a", "b", 1)]),
            Err(OpsError::EditCount {
                number: 1,
                expected: 1,
                found: 2,
                ..
            })
        ));
        assert!(matches!(
            apply("a", &[replace("", "b", 1)]),
            Err(OpsError::InvalidInput(_))
        ));
        // Expecting none is a way to assert absence.
        assert_eq!(apply("a", &[replace("z", "b", 0)]).unwrap(), "a");
    }
}
