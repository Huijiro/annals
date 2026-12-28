//! What one in-repo file is, and what it says about itself: its Kind, title, Slug and, for an
//! ADR written the Nygard or MADR way, its status, date and supersede links.

use std::ops::Range;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use pulldown_cmark::{Event, HeadingLevel, Tag, TagEnd};
use yaml_serde::{Mapping, Value};

use super::links::{self, Link};
use crate::document::{AdrStatus, Kind, NameError, Slug, slugify};

/// Where ADRs are conventionally kept, at any depth of the repository.
const ADR_DIRS: [(&str, &str); 3] = [("docs", "adr"), ("doc", "adr"), ("docs", "decisions")];

/// Files of an ADR folder that are about the ADRs rather than one of them.
const NOT_DECISIONS: [&str; 5] = [
    "readme",
    "index",
    "template",
    "adr-template",
    "0000-template",
];

/// One file, read.
#[derive(Debug)]
pub(super) struct Draft {
    /// Relative to the repository root.
    pub path: String,
    pub kind: Kind,
    pub title: String,
    pub tags: Vec<String>,
    /// Still with the links as the file wrote them.
    pub body: String,
    pub slug: Slug,
    /// The file's numbered name, which stays a name of the Document.
    pub alias: Option<Slug>,
    /// ADRs only, as are the fields below.
    pub stated: Stated,
    pub date: Option<Timestamp>,
    pub notes: Vec<String>,
}

/// What an ADR says about its standing.
#[derive(Debug, Default)]
pub(super) struct Stated {
    pub status: Option<AdrStatus>,
    pub superseded: bool,
    /// A status that is none of ours, as written.
    pub unknown: Option<String>,
    pub supersedes: Vec<Mention>,
    pub superseded_by: Vec<Mention>,
    /// What it says about ADRs that replace each other only in part, as written. Both still
    /// hold, so neither is recorded as superseded.
    pub partial: Vec<String>,
}

/// Another ADR, as one names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Mention {
    pub written: String,
    pub to: Named,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Named {
    /// Relative to the repository root.
    Path(String),
    Number(u32),
}

struct Heading {
    level: HeadingLevel,
    text: String,
    range: Range<usize>,
}

fn headings(text: &str) -> Vec<Heading> {
    let mut found = Vec::new();
    let mut open: Option<Heading> = None;
    for (event, range) in links::parser(text).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                open = Some(Heading {
                    level,
                    text: String::new(),
                    range,
                });
            }
            Event::End(TagEnd::Heading(_)) => found.extend(open.take()),
            Event::Text(part) | Event::Code(part) => {
                if let Some(heading) = &mut open {
                    heading.text.push_str(&part);
                }
            }
            _ => {}
        }
    }
    found
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// A file name without its leading ADR number or date.
struct Numbered<'a> {
    number: Option<u32>,
    rest: &'a str,
    prefixed: bool,
}

fn numbered(stem: &str) -> Numbered<'_> {
    let separator = |c: char| matches!(c, '-' | '_' | '.' | ' ');
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let dated = |length: usize, pattern: &str| {
        stem.len() > length
            && stem.is_char_boundary(length)
            && stem[..length]
                .chars()
                .zip(pattern.chars())
                .all(|(c, want)| match want {
                    'd' => c.is_ascii_digit(),
                    want => c == want,
                })
            && stem[length..].starts_with(separator)
    };
    for (length, pattern) in [(10, "dddd-dd-dd"), (8, "dddddddd")] {
        if dated(length, pattern) {
            return Numbered {
                number: None,
                rest: stem[length..].trim_start_matches(separator),
                prefixed: true,
            };
        }
    }
    let bare = match stem.get(..3) {
        Some(word) if word.eq_ignore_ascii_case("adr") => stem[3..].trim_start_matches(separator),
        _ => stem,
    };
    let length = digits(bare);
    let rest = &bare[length..];
    match bare[..length].parse() {
        Ok(number) if length <= 6 && (rest.is_empty() || rest.starts_with(separator)) => Numbered {
            number: Some(number),
            rest: rest.trim_start_matches(separator),
            prefixed: true,
        },
        _ => Numbered {
            number: None,
            rest: stem,
            prefixed: false,
        },
    }
}

/// The ADR number in a file's name.
pub(super) fn number_of(path: &str) -> Option<u32> {
    numbered(file_stem(path)).number
}

fn in_adr_folder(path: &str) -> bool {
    let folders: Vec<&str> = path.split('/').collect();
    let folders = &folders[..folders.len().saturating_sub(1)];
    folders.windows(2).any(|pair| {
        ADR_DIRS.iter().any(|(outer, inner)| {
            pair[0].eq_ignore_ascii_case(outer) && pair[1].eq_ignore_ascii_case(inner)
        })
    })
}

fn looks_like_adr(path: &str, front: &Front, headings: &[Heading], preamble: &str) -> bool {
    let stem = file_stem(path);
    if !in_adr_folder(path)
        || NOT_DECISIONS
            .iter()
            .any(|name| stem.eq_ignore_ascii_case(name))
    {
        return false;
    }
    number_of(path).is_some()
        || front.has("status")
        || preamble
            .lines()
            .any(|line| field(line).is_some_and(|(key, _)| key == "status"))
        || headings.iter().any(|heading| {
            [
                "status",
                "context",
                "decision",
                "context and problem statement",
            ]
            .iter()
            .any(|name| heading.text.trim().eq_ignore_ascii_case(name))
        })
}

/// The frontmatter a file came with, from which known fields are taken.
#[derive(Default)]
struct Front(Vec<(Value, Value)>);

impl Front {
    fn matches(key: &Value, name: &str) -> bool {
        matches!(key, Value::String(key) if key.eq_ignore_ascii_case(name))
    }

    fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(key, _)| Self::matches(key, name))
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.0.iter().position(|(key, _)| Self::matches(key, name))
    }

    /// The values of a field: one, or those of a list. `None` without the field, or when it
    /// holds something that is not text.
    fn values(&self, name: &str) -> Option<Vec<String>> {
        let scalar = |value: &Value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        };
        match &self.0[self.position(name)?].1 {
            Value::Sequence(values) => values.iter().map(scalar).collect(),
            value => scalar(value).map(|value| vec![value]),
        }
    }

    fn remove(&mut self, name: &str) {
        if let Some(at) = self.position(name) {
            self.0.remove(at);
        }
    }

    /// Removes a field, giving its values. One that is not text stays.
    fn take(&mut self, name: &str) -> Vec<String> {
        let Some(values) = self.values(name) else {
            return Vec::new();
        };
        self.remove(name);
        values
    }

    /// What was not taken, as a code block to keep at the head of the body.
    fn leftover(self) -> Result<Option<String>, yaml_serde::Error> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let mapping: Mapping = self.0.into_iter().collect();
        let yaml = yaml_serde::to_string(&mapping)?;
        Ok(Some(format!("~~~yaml\n{yaml}~~~\n\n")))
    }
}

/// Splits off the YAML frontmatter, if the file starts with some.
fn frontmatter(text: &str) -> (Front, &str, Option<String>) {
    let none = (Front::default(), text, None);
    let Some(rest) = text.strip_prefix("---\n") else {
        return none;
    };
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if matches!(line.trim_end(), "---" | "...") {
            let body = rest[at + line.len()..].trim_start_matches('\n');
            return match yaml_serde::from_str::<Value>(&rest[..at]) {
                Ok(Value::Mapping(mapping)) => (Front(mapping.into_iter().collect()), body, None),
                Ok(Value::Null) => (Front::default(), body, None),
                Ok(_) => none,
                Err(error) => (
                    Front::default(),
                    text,
                    Some(format!(
                        "its frontmatter is not YAML, so it stays in the body: {error}"
                    )),
                ),
            };
        }
        at += line.len();
    }
    none
}

/// A `Key: value` line, however it is bulleted or emphasised, for the keys ADRs use.
fn field(line: &str) -> Option<(&'static str, &str)> {
    let start = line.trim_start_matches([' ', '\t', '*', '-', '+', '_']);
    let (key, value) = start.split_once(':')?;
    let key = key.trim_end_matches(['*', '_', ' ']);
    let key = [
        ("status", "status"),
        ("date", "date"),
        ("supersedes", "supersedes"),
        ("supercedes", "supersedes"),
        ("superseded by", "superseded by"),
        ("superceded by", "superseded by"),
    ]
    .into_iter()
    .find(|(written, _)| key.eq_ignore_ascii_case(written))?
    .1;
    Some((
        key,
        value.trim_start_matches(['*', '_', ' ', '\t']).trim_end(),
    ))
}

fn parse_date(text: &str) -> Option<Timestamp> {
    let text = text.trim().trim_matches(['"', '\'', '*', '_']);
    if let Ok(at) = text.parse::<Timestamp>() {
        return Some(at);
    }
    let day: Date = text.get(..10)?.replace('/', "-").parse().ok()?;
    TimeZone::UTC.to_timestamp(day.at(0, 0, 0, 0)).ok()
}

/// The numbers and file names a text without links refers to ADRs by.
fn bare_mentions(source: &str, text: &str) -> Vec<Mention> {
    text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '[' | ']' | ':'))
        .filter_map(|word| {
            let word = word.trim_matches(['.', '*', '_', '`', '"', '\'']);
            let to = if word.ends_with(".md") {
                Named::Path(links::target(source, word)?.path)
            } else {
                let digits = match word.get(..3) {
                    Some(prefix) if prefix.eq_ignore_ascii_case("adr") => &word[3..],
                    _ => word,
                };
                let digits = digits.trim_start_matches(['-', '_', '#']);
                if digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                Named::Number(digits.parse().ok()?)
            };
            Some(Mention {
                written: word.to_owned(),
                to,
            })
        })
        .collect()
}

/// The ADRs a stretch of text refers to: those it links to, or failing links, those it names.
fn mentions(source: &str, text: &str, links: &[&Link], offset: usize) -> Vec<Mention> {
    if links.is_empty() {
        return bare_mentions(source, text);
    }
    links
        .iter()
        .flat_map(|link| {
            let written = text
                .get(link.range.start - offset..link.range.end - offset)
                .unwrap_or(text);
            match links::target(source, &link.destination) {
                Some(target) => vec![Mention {
                    written: written.to_owned(),
                    to: Named::Path(target.path),
                }],
                None => bare_mentions(source, written),
            }
        })
        .collect()
}

/// Where a word saying "in part" starts, if `text` ends with one.
fn part_before(text: &str) -> Option<usize> {
    let trimmed = text.trim_end();
    ["partially", "partly", "in part"]
        .iter()
        .find_map(|word| trimmed.strip_suffix(word))
        .filter(|rest| !rest.ends_with(char::is_alphanumeric))
        .map(str::len)
}

/// Whether a relation holds only in part, going by the rest of its sentence.
fn part_after(text: &str) -> bool {
    let sentence = [". ", ": ", ";"]
        .iter()
        .filter_map(|end| text.find(end))
        .min()
        .map_or(text, |end| &text[..end]);
    let words: Vec<&str> = sentence
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    words
        .iter()
        .any(|word| matches!(*word, "partially" | "partly"))
        || words
            .windows(2)
            .any(|pair| matches!(pair, ["in", "part"] | ["part" | "parts", "of"]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    Supersedes,
    SupersededBy,
}

impl Stated {
    fn relate(&mut self, relation: Relation, mentions: Vec<Mention>) {
        let list = match relation {
            Relation::Supersedes => &mut self.supersedes,
            Relation::SupersededBy => {
                self.superseded = true;
                &mut self.superseded_by
            }
        };
        for mention in mentions {
            if !list.contains(&mention) {
                list.push(mention);
            }
        }
    }

    /// Reads one line that is about the status, such as `Accepted` or `Superseded by [..](..)`.
    /// `links` are those of the line, placed relative to `offset`.
    fn read(&mut self, source: &str, line: &str, links: &[&Link], offset: usize) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        // The placeholder of a template lists every status there is.
        if trimmed.trim_start_matches(['"', '\'']).starts_with('{') || trimmed.contains(" | ") {
            self.unknown.get_or_insert_with(|| trimmed.to_owned());
            return;
        }
        let lower = line.to_ascii_lowercase();
        let linked = |at: usize| {
            links
                .iter()
                .any(|link| (link.range.start - offset..link.range.end - offset).contains(&at))
        };
        let mut relations: Vec<usize> = ["supersede", "supercede"]
            .iter()
            .flat_map(|word| lower.match_indices(word).map(|(at, _)| at))
            .filter(|&at| !linked(at))
            .collect();
        relations.sort_unstable();

        // A link's text and destination are not what the line says about it.
        let prose: String = lower
            .char_indices()
            .map(|(at, c)| if linked(at) { '_' } else { c })
            .collect();
        let masked = prose.len() == lower.len();
        let said = if masked { &prose } else { &lower };
        let starts: Vec<(usize, Option<usize>)> = relations
            .iter()
            .map(|&start| (start, part_before(&said[..start])))
            .collect();

        let first = starts
            .first()
            .map_or(lower.len(), |(start, part)| part.unwrap_or(*start));
        let head = &lower[..first];
        let word = head
            .split(|c: char| !c.is_alphabetic())
            .find(|word| !word.is_empty());
        let status = match word {
            Some("accepted" | "approved" | "decided") => Some(AdrStatus::Accepted),
            Some("proposed" | "draft" | "pending") => Some(AdrStatus::Proposed),
            Some("rejected" | "declined") => Some(AdrStatus::Rejected),
            Some("deprecated" | "obsolete") => Some(AdrStatus::Deprecated),
            _ => None,
        };
        match status {
            Some(status) => {
                self.status.get_or_insert(status);
            }
            None if word.is_some() && relations.is_empty() => {
                self.unknown.get_or_insert_with(|| trimmed.to_owned());
            }
            None => {}
        }

        for (index, &(start, part)) in starts.iter().enumerate() {
            let end = starts
                .get(index + 1)
                .map_or(line.len(), |(start, part)| part.unwrap_or(*start));
            // Both spellings are as long as each other.
            let after = &lower[start + "supersede".len()..end];
            let relation = match after.chars().next() {
                Some('s') => Relation::Supersedes,
                Some('d') => Relation::SupersededBy,
                _ => continue,
            };
            if part.is_some() || part_after(&said[start..end]) {
                self.partial.push(trimmed.to_owned());
                // What is replaced in part had been accepted, and still is.
                if relation == Relation::SupersededBy {
                    self.status.get_or_insert(AdrStatus::Accepted);
                }
                continue;
            }
            let within: Vec<&Link> = links
                .iter()
                .copied()
                .filter(|link| (start..end).contains(&(link.range.start - offset)))
                .collect();
            let text = &line[start..end];
            self.relate(relation, mentions(source, text, &within, offset + start));
        }
    }

    /// Reads the value of a field or frontmatter key that names a relation.
    fn read_relation(
        &mut self,
        source: &str,
        relation: Relation,
        value: &str,
        links: &[&Link],
        offset: usize,
    ) {
        if value.trim().is_empty() {
            return;
        }
        if part_after(&value.to_ascii_lowercase()) {
            self.partial.push(value.trim().to_owned());
        } else {
            self.relate(relation, mentions(source, value, links, offset));
        }
    }
}

/// The lines of `body[range]`, each with the links in it.
fn lines<'a>(
    body: &'a str,
    range: Range<usize>,
    links: &'a [Link],
) -> impl Iterator<Item = (usize, &'a str, Vec<&'a Link>)> {
    let mut at = range.start;
    body[range].split_inclusive('\n').map(move |line| {
        let start = at;
        at += line.len();
        let within = links
            .iter()
            .filter(|link| link.range.start >= start && link.range.end <= start + line.len())
            .collect();
        (start, line.trim_end(), within)
    })
}

/// What the body of a Nygard or MADR record says: `Key: value` lines ahead of its first
/// section, and its `Status` and `Date` sections.
fn read_body(
    source: &str,
    body: &str,
    headings: &[Heading],
    preamble: usize,
    stated: &mut Stated,
    date: &mut Option<Timestamp>,
) {
    let links = links::links(body);
    let mut regions = vec![(0..preamble, None)];
    for (index, heading) in headings.iter().enumerate() {
        let name = heading.text.trim();
        let name = ["status", "date"]
            .into_iter()
            .find(|known| name.eq_ignore_ascii_case(known));
        if let Some(name) = name {
            let end = headings[index + 1..]
                .iter()
                .find(|next| next.level <= heading.level)
                .map_or(body.len(), |next| next.range.start);
            regions.push((heading.range.end..end, Some(name)));
        }
    }
    for (range, section) in regions {
        for (start, line, within) in lines(body, range, &links) {
            if let Some((key, value)) = field(line) {
                let offset = start + (value.as_ptr() as usize - line.as_ptr() as usize);
                match key {
                    "status" => stated.read(source, value, &within, offset),
                    "date" => *date = date.or_else(|| parse_date(value)),
                    "supersedes" => {
                        stated.read_relation(source, Relation::Supersedes, value, &within, offset);
                    }
                    _ => {
                        stated.read_relation(
                            source,
                            Relation::SupersededBy,
                            value,
                            &within,
                            offset,
                        );
                    }
                }
                continue;
            }
            match section {
                Some("status") => stated.read(source, line, &within, start),
                Some(_) => *date = date.or_else(|| parse_date(line)),
                None => {}
            }
        }
    }
}

/// Reads what MADR keeps in frontmatter. A field is only removed when the Document says all
/// that it did; anything more stays with the body.
fn read_front(source: &str, front: &mut Front, stated: &mut Stated, date: &mut Option<Timestamp>) {
    if let Some(written) = front
        .values("date")
        .and_then(|values| values.into_iter().next())
        && let Some(at) = parse_date(&written)
    {
        *date = Some(at);
        // A day or a timestamp says nothing more than the Document will.
        if written.len() == "yyyy-mm-dd".len() || written.parse::<Timestamp>().is_ok() {
            front.remove("date");
        }
    }
    if let Some(values) = front.values("status") {
        for value in &values {
            let links = links::links(value);
            stated.read(source, value, &links.iter().collect::<Vec<_>>(), 0);
        }
        if let [value] = values.as_slice()
            && value
                .trim()
                .to_ascii_lowercase()
                .parse::<AdrStatus>()
                .is_ok()
        {
            front.remove("status");
        }
    }
    let relations = [
        ("supersedes", Relation::Supersedes),
        ("supercedes", Relation::Supersedes),
        ("superseded-by", Relation::SupersededBy),
        ("superseded_by", Relation::SupersededBy),
        ("superseded by", Relation::SupersededBy),
    ];
    for (key, relation) in relations {
        for value in front.values(key).unwrap_or_default() {
            let links = links::links(&value);
            stated.read_relation(
                source,
                relation,
                &value,
                &links.iter().collect::<Vec<_>>(),
                0,
            );
        }
    }
}

/// One line of text, which is all a title or tag may be.
fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `3. Use Rust` and `ADR-3: Use Rust` are titles with a number in front.
fn without_number(title: &str) -> &str {
    let (adr, rest) = match title.get(..3) {
        Some(word) if word.eq_ignore_ascii_case("adr") => {
            (true, title[3..].trim_start_matches([' ', '-', '_']))
        }
        _ => (false, title),
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return title;
    }
    let after = &rest[digits..];
    let separators: &[char] = if adr {
        &['.', ':', ')', '-', '–', '—']
    } else {
        &['.', ':', ')']
    };
    match after.trim_start().strip_prefix(separators) {
        Some(name) if name.starts_with(char::is_whitespace) && !name.trim().is_empty() => {
            name.trim_start()
        }
        _ => title,
    }
}

/// Reads a file. `forced` is the Kind the caller asked for; without it a file is an ADR if it
/// looks like one where ADRs are kept, and otherwise a Doc.
pub(super) fn draft(path: &str, text: &str, forced: Option<Kind>) -> Result<Draft, NameError> {
    let text = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n");
    let (mut front, rest, problem) = frontmatter(&text);
    let headings = headings(rest);
    let preamble = headings
        .iter()
        .find(|heading| heading.level != HeadingLevel::H1)
        .map_or(rest.len(), |heading| heading.range.start);
    let kind = forced.unwrap_or_else(|| {
        if looks_like_adr(path, &front, &headings, &rest[..preamble]) {
            Kind::Adr
        } else {
            Kind::Doc
        }
    });
    let mut notes: Vec<String> = problem.into_iter().collect();
    let mut stated = Stated::default();
    let mut date = None;
    if kind == Kind::Adr {
        read_front(path, &mut front, &mut stated, &mut date);
        read_body(path, rest, &headings, preamble, &mut stated, &mut date);
        stated.partial.dedup();
        notes.extend(stated.partial.iter().map(|said| {
            format!(
                "it says {said:?}. Neither ADR is recorded as superseded, since both still hold \
                 in part"
            )
        }));
    }

    let stem = file_stem(path);
    let clean = |title: &str| {
        let title = one_line(title);
        match kind {
            Kind::Adr => without_number(&title).to_owned(),
            _ => title,
        }
    };
    let given = front
        .take("title")
        .first()
        .map(|title| clean(title))
        .filter(|title| !title.is_empty());
    let heading = headings
        .iter()
        .find(|heading| heading.level == HeadingLevel::H1)
        .map(|heading| (clean(&heading.text), &heading.range))
        .filter(|(title, _)| !title.is_empty());
    let title = given
        .or_else(|| heading.as_ref().map(|(title, _)| title.clone()))
        .unwrap_or_else(|| one_line(stem));
    // A Journal Entry has no title of its own, so its heading stays with it.
    let body = match &heading {
        Some((found, range))
            if kind != Kind::Journal
                && *found == title
                && rest[..range.start].trim().is_empty() =>
        {
            rest[range.end..].trim_start_matches('\n')
        }
        _ => rest,
    };

    let mut tags: Vec<String> = Vec::new();
    for value in front.take("tags") {
        for tag in value.split(',').map(one_line) {
            if !tag.is_empty() && !tags.contains(&tag) {
                tags.push(tag);
            }
        }
    }
    let chosen = front.take("slug").first().and_then(|slug| slugify(slug));
    let name = numbered(stem);
    let natural = match kind {
        Kind::Adr => slugify(name.rest).or_else(|| slugify(&title)),
        _ => slugify(stem).or_else(|| slugify(&title)),
    };
    let slug = match chosen.or(natural) {
        Some(slug) => slug,
        None => Slug::new("document")?,
    };
    let alias = (kind == Kind::Adr && name.prefixed)
        .then(|| slugify(stem))
        .flatten()
        .filter(|alias| *alias != slug);
    let body = match front.leftover() {
        Ok(Some(block)) => format!("{block}{body}"),
        Ok(None) => body.to_owned(),
        Err(error) => {
            notes.push(format!(
                "some of its frontmatter could not be kept: {error}"
            ));
            body.to_owned()
        }
    };
    Ok(Draft {
        path: path.to_owned(),
        kind,
        title,
        tags,
        body,
        slug,
        alias,
        stated,
        date,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &str, text: &str) -> Draft {
        draft(path, text, None).unwrap()
    }

    fn mentioned(mentions: &[Mention]) -> Vec<Named> {
        mentions.iter().map(|mention| mention.to.clone()).collect()
    }

    fn path(path: &str) -> Named {
        Named::Path(path.to_owned())
    }

    #[test]
    fn a_nygard_record() {
        let found = read(
            "doc/adr/0003-use-rust.md",
            "# 3. Use Rust\n\nDate: 2020-02-03\n\n## Status\n\nAccepted\n\n\
             Supercedes [2. Use C](0002-use-c.md)\n\nAmends [1. Record](0001-record.md)\n\n\
             Superceded by [4. Superseded things](0004-superseded-things.md)\n\n\
             ## Context\n\nStatus: not this one.\n",
        );
        assert_eq!(found.kind, Kind::Adr);
        assert_eq!(found.title, "Use Rust");
        assert_eq!(found.slug.as_str(), "use-rust");
        assert_eq!(found.alias.unwrap().as_str(), "0003-use-rust");
        assert_eq!(number_of(&found.path), Some(3));
        assert_eq!(found.date, Some("2020-02-03T00:00:00Z".parse().unwrap()));
        assert_eq!(found.stated.status, Some(AdrStatus::Accepted));
        assert!(found.stated.superseded);
        assert_eq!(
            mentioned(&found.stated.supersedes),
            [path("doc/adr/0002-use-c.md")]
        );
        assert_eq!(
            mentioned(&found.stated.superseded_by),
            [path("doc/adr/0004-superseded-things.md")]
        );
        assert!(found.body.starts_with("Date: 2020-02-03\n"));
    }

    #[test]
    fn a_madr_record_with_frontmatter() {
        let found = read(
            "docs/decisions/0007-pick.md",
            "---\nstatus: \"superseded by [ADR-0009](0009-again.md)\"\ndate: 2023-04-05\n\
             deciders: THISISAVERYLONGANDVERYOBVIOUSTESTVALUE\ntags: [a, b]\n---\n\
             # Pick one\n\n## Context and Problem Statement\n\nWhich?\n",
        );
        assert_eq!(found.title, "Pick one");
        assert_eq!(found.tags, ["a", "b"]);
        assert!(found.stated.superseded);
        assert_eq!(found.stated.status, None);
        assert_eq!(
            mentioned(&found.stated.superseded_by),
            [path("docs/decisions/0009-again.md")]
        );
        let kept = "~~~yaml\nstatus: superseded by [ADR-0009](0009-again.md)\n\
                    deciders: THISISAVERYLONGANDVERYOBVIOUSTESTVALUE\n~~~\n\n## Context";
        assert!(found.body.starts_with(kept), "{}", found.body);
    }

    #[test]
    fn a_madr_record_with_a_list() {
        let found = read(
            "docs/adr/0002-b.md",
            "# ADR-2: Second\r\n\r\n* Status: accepted, supersedes ADR-0001 and #5\r\n\
             * Date: 2021-01-01\r\n\r\n## Context\r\n",
        );
        assert_eq!(found.title, "Second");
        assert_eq!(found.stated.status, Some(AdrStatus::Accepted));
        assert_eq!(
            mentioned(&found.stated.supersedes),
            [Named::Number(1), Named::Number(5)]
        );
        assert!(!found.stated.superseded);
    }

    #[test]
    fn a_record_replaced_in_part_still_holds() {
        for status in [
            "Accepted (2026-01-02). **Partially superseded 2026-02-03** by [`0002-b.md`](0002-b.md): \
             the key is new.",
            "Partly superseded by ADR-0002",
            "Superseded in part by ADR-0002",
            "Supersedes ADR-0002 (partially)",
            "Accepted, supersedes parts of ADR-0002",
        ] {
            let found = read(
                "docs/adr/0001-a.md",
                &format!("# A\n\n**Status:** {status}\n"),
            );
            let stated = &found.stated;
            assert!(!stated.superseded, "{status}");
            assert_eq!(stated.supersedes, [], "{status}");
            assert_eq!(stated.superseded_by, [], "{status}");
            assert_eq!(found.notes.len(), 1, "{status}: {:?}", found.notes);
            if !status.starts_with("Supersedes") {
                assert_eq!(stated.status, Some(AdrStatus::Accepted), "{status}");
            }
        }
        // Each relation is judged by its own words.
        let mixed = read(
            "docs/adr/0003-c.md",
            "# C\n\n## Status\n\nSupersedes ADR-0001. Partially superseded by ADR-0004\n",
        );
        assert_eq!(mentioned(&mixed.stated.supersedes), [Named::Number(1)]);
        assert!(!mixed.stated.superseded);
        let titled = read(
            "docs/adr/0005-e.md",
            "# E\n\n## Status\n\nSuperseded by [Partially apply](0006-partially-apply.md)\n",
        );
        assert!(titled.stated.superseded);
    }

    #[test]
    fn templates_and_strange_statuses_are_reported() {
        for status in [
            "{proposed | rejected | accepted | superseded by [ADR-0005](0005-x.md)}",
            "On hold",
        ] {
            let found = read(
                "docs/adr/0001-a.md",
                &format!("# A\n\n## Status\n\n{status}\n"),
            );
            assert_eq!(found.stated.status, None, "{status}");
            assert!(!found.stated.superseded, "{status}");
            assert_eq!(found.stated.unknown.as_deref(), Some(status));
        }
    }

    #[test]
    fn what_is_not_a_decision_is_a_doc() {
        for (path, text) in [
            ("docs/adr/README.md", "# Decisions\n"),
            ("docs/adr/notes.md", "# Notes\n"),
            ("CONTEXT.md", "# Context\n\n## Context\n"),
            ("notes/0001-a.md", "# 1. A\n\n## Status\n\nAccepted\n"),
        ] {
            let found = read(path, text);
            assert_eq!(found.kind, Kind::Doc, "{path}");
            assert_eq!(found.alias, None);
        }
        assert_eq!(read("notes/01-intro.md", "x").slug.as_str(), "01-intro");
    }

    #[test]
    fn names_come_from_the_file_or_the_title() {
        let dated = read("docs/adr/2024-01-02-use-x.md", "## Decision\n");
        assert_eq!(dated.kind, Kind::Adr);
        assert_eq!(dated.slug.as_str(), "use-x");
        assert_eq!(dated.alias.unwrap().as_str(), "2024-01-02-use-x");
        let bare = read("docs/adr/0012.md", "# 12. Only a number\n");
        assert_eq!(bare.slug.as_str(), "only-a-number");
        assert_eq!(bare.alias.unwrap().as_str(), "0012");
        assert_eq!(read("ünï.md", "# 2020 roadmap\n").title, "2020 roadmap");
    }
}
