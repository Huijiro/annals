//! `import` (spec §13), which only the CLI offers: in-repo Markdown becomes Documents.

mod links;
mod plan;
mod source;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use annals_git::Repo;
use jiff::Timestamp;

use self::plan::{Earlier, Older, Planned, plan};
use self::source::{Draft, draft};
use super::config::UserConfig;
use super::engine::{Engine, place};
use super::queries::{RESOURCE_SCHEME, name_of};
use super::resolve::resolve;
use super::types::{
    ImportItem, ImportRequest, ImportResponse, Meta, RewrittenLink, SkippedSource, StoreInfo,
    Warning, WarningCode,
};
use super::writes::{commit_warning_code, warn_of_rules};
use super::{OpsError, Result};
use crate::change::{Author, ImportSource};
use crate::document::{DocRef, Kind};
use crate::project::{
    Committed, NewDocument, NewEntry, Project, ProjectError, Provenance, WriteContext,
};
use crate::reference::repo_references;
use crate::secrets::{ALLOW, GITLEAKS_CONFIG, Secrets};
use crate::state::ProjectState;
use crate::store::{DocId, ProjectId, RevId};

/// A file to import, as it is on disk.
struct Found {
    path: String,
    text: String,
    hash: String,
}

/// A file that an earlier run turned into a Revision.
struct Record {
    path: String,
    hash: String,
    doc: DocId,
    rev: RevId,
}

/// A file ready to commit: planned, with its links rewritten.
struct Ready {
    planned: Planned,
    body: String,
    links: Vec<RewrittenLink>,
    hash: String,
}

/// What a run would do, as far as the Project and the files say.
struct Batch {
    ready: Vec<Ready>,
    skipped: Vec<SkippedSource>,
    /// Files whose content a Document already holds, with their hashes, which `--remove`
    /// may delete as well.
    held: Vec<(String, String)>,
    /// What of the repository's rules for secrets could not be used.
    rule_problems: Vec<String>,
}

impl Engine {
    /// Imports files and directories of the repository as Documents. Nothing in the
    /// repository is changed unless `remove` is set, and then only once all are committed.
    pub async fn import(
        &self,
        roots: &[PathBuf],
        request: ImportRequest,
    ) -> Result<ImportResponse> {
        if request.paths.is_empty() {
            return Err(OpsError::InvalidInput(
                "name the files or directories to import".to_owned(),
            ));
        }
        if request.dry_run {
            self.preview(roots, request).await
        } else {
            self.run_import(roots, request).await
        }
    }

    /// Works the batch out without writing anything, not even a Store that is missing.
    async fn preview(&self, roots: &[PathBuf], request: ImportRequest) -> Result<ImportResponse> {
        let config_path = self.settings.config_path.clone();
        let cwd = self.settings.cwd.clone();
        let roots = roots.to_vec();
        let repo_path = request.repo_path.clone();
        let resolution = tokio::task::spawn_blocking(move || {
            let config = UserConfig::load(config_path.as_deref())?;
            resolve(&config, &cwd, &roots, repo_path.as_deref())
        })
        .await??;
        let (repo, project) = (resolution.repo, resolution.project);
        let at = place(resolution.store)?;
        let url = at.url.clone();
        let mut warnings = Vec::new();
        let (existing, store_id) = match self.open_at(&at.url, at.folder, at.config, false).await {
            Ok(opened) => {
                let id = opened.store.id().to_string();
                let existing = Project::open_read_only(opened.store, project.clone()).await?;
                if let Some(halt) = existing.sync_readable().await? {
                    warnings.push(Warning::new(
                        WarningCode::Halted,
                        format!(
                            "the Change Log cannot be read past entry {}, so this would be \
                             refused until that is fixed",
                            halt.seq
                        ),
                    ));
                }
                (Some(existing), id)
            }
            Err(OpsError::StoreMissing { .. }) => (None, String::new()),
            Err(error) => return Err(error),
        };
        let state = match &existing {
            Some(existing) => existing.state().await,
            None => ProjectState::default(),
        };
        let batch = self
            .batch(&repo, &project, existing.as_ref(), &state, &request)
            .await?;
        let removed = if request.remove {
            batch
                .held
                .iter()
                .map(|(path, _)| path.clone())
                .chain(
                    batch
                        .ready
                        .iter()
                        .map(|ready| ready.planned.draft.path.clone()),
                )
                .collect()
        } else {
            Vec::new()
        };
        let documents = batch
            .ready
            .iter()
            .map(|ready| item(ready, &batch.ready, &state))
            .collect();
        warnings.extend(batch.rule_problems.iter().map(|problem| {
            Warning::new(
                WarningCode::SecretRules,
                format!("{GITLEAKS_CONFIG} {problem}, so it was not used to look for secrets"),
            )
        }));
        Ok(ImportResponse {
            meta: Meta {
                project,
                store: StoreInfo { id: store_id, url },
                as_of: state.head(),
                warnings,
            },
            dry_run: true,
            documents,
            skipped: batch.skipped,
            removed,
        })
    }

    async fn run_import(
        &self,
        roots: &[PathBuf],
        request: ImportRequest,
    ) -> Result<ImportResponse> {
        let (mut session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let project = &handle.project;
        project.sync().await?;
        let state = project.state().await;
        let repo = session.repo.clone();
        let Batch {
            ready,
            mut skipped,
            mut held,
            rule_problems,
        } = self
            .batch(&repo, project.id(), Some(project), &state, &request)
            .await?;

        warn_of_rules(&mut session, &rule_problems);

        // Where each file of the plan ended up.
        let interrupted = |path: &str, done: usize, source: OpsError| OpsError::ImportInterrupted {
            path: path.to_owned(),
            done,
            total: ready.len(),
            source: Box::new(source),
        };
        if !ready.is_empty() {
            let what = format!("import {} file(s)", ready.len());
            project.hold_writes(&context, &what).await?;
        }
        let mut written: Vec<DocId> = Vec::with_capacity(ready.len());
        let mut documents = Vec::with_capacity(ready.len());
        for file in &ready {
            let path = &file.planned.draft.path;
            let committed = commit(project, &context, &repo, file, &written).await;
            let committed = match committed {
                Ok(committed) => committed,
                Err(error) => {
                    let kept = project.publish().await;
                    handle.forget_sync().await;
                    let done = if kept.is_ok() { written.len() } else { 0 };
                    return Err(interrupted(path, done, error));
                }
            };
            for warning in &committed.warnings {
                session.warn(Warning::new(
                    commit_warning_code(warning),
                    warning.to_string(),
                ));
            }
            let doc = committed
                .entry
                .change
                .doc()
                .ok_or_else(|| OpsError::NotFound {
                    what: format!("the Document of Change Log entry {}", committed.entry.seq),
                })?;
            written.push(doc);
            let mut described = item(file, &ready, &state);
            described.id = Some(doc);
            described.committed = Some(committed.entry.seq);
            documents.push(described);
            held.push((path.clone(), file.hash.clone()));
        }

        // Only now may the originals go.
        if let Err(error) = project.publish().await {
            handle.forget_sync().await;
            return Err(interrupted("the files", 0, error.into()));
        }

        let mut removed = Vec::new();
        if request.remove {
            let repo = repo.clone();
            let (gone, kept) = tokio::task::spawn_blocking(move || remove(&repo, held)).await?;
            removed = gone;
            for (path, reason) in kept {
                session.warn(Warning::new(
                    WarningCode::NotRemoved,
                    format!("{path} was not removed: {reason}"),
                ));
            }
        }
        let index_failure = match session.catch_up(true).await {
            Ok(caught_up) => caught_up.index_error.map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        if let Some(failure) = index_failure {
            session.warn(Warning::new(
                WarningCode::IndexNotUpdated,
                format!("the import is committed, but search does not show it yet: {failure}"),
            ));
        }
        let as_of = project.state().await.head();
        skipped.sort_by(|a, b| a.source.cmp(&b.source));
        Ok(ImportResponse {
            meta: session.meta(as_of),
            dry_run: false,
            documents,
            skipped,
            removed,
        })
    }

    async fn batch(
        &self,
        repo: &Repo,
        id: &ProjectId,
        project: Option<&Project>,
        state: &ProjectState,
        request: &ImportRequest,
    ) -> Result<Batch> {
        let base = match &request.repo_path {
            Some(path) => self.settings.cwd.join(path),
            None => self.settings.cwd.clone(),
        };
        let (found, mut skipped, secrets) = {
            let repo = repo.clone();
            let paths = request.paths.clone();
            tokio::task::spawn_blocking(move || {
                let (found, skipped) = gather(&repo, &base, &paths)?;
                Ok::<_, OpsError>((found, skipped, Secrets::of(repo.root())))
            })
            .await??
        };
        let records = match project {
            Some(project) => records(project, state).await?,
            None => Vec::new(),
        };
        let live = |record: &Record| {
            state
                .document(record.doc)
                .filter(|document| document.removed.is_none())
        };

        let mut drafts = Vec::new();
        let mut hashes = BTreeMap::new();
        let mut held = Vec::new();
        for file in found {
            let of_path = || records.iter().filter(|record| record.path == file.path);
            let same = of_path()
                .filter(|record| record.hash == file.hash)
                .max_by_key(|record| live(record).is_some());
            if let Some(record) = same {
                let document = state.document(record.doc);
                let name = document.map(name_of);
                let gone = match live(record) {
                    None => ", which has since been removed",
                    Some(document) if document.erased(record.rev).is_some() => {
                        ", from which it has since been erased"
                    }
                    Some(_) => {
                        held.push((file.path.clone(), file.hash.clone()));
                        ""
                    }
                };
                skipped.push(SkippedSource {
                    reason: format!(
                        "already imported as {}{gone}",
                        name.as_deref().unwrap_or("a Document")
                    ),
                    source: file.path,
                    document: name,
                });
                continue;
            }
            if let Some(document) = of_path().find_map(live) {
                let name = name_of(document);
                skipped.push(SkippedSource {
                    reason: format!(
                        "changed since it was imported as {name}. Revise that Document instead"
                    ),
                    source: file.path,
                    document: Some(name),
                });
                continue;
            }
            if let Some(secret) = secrets.find(&file.text, Some(&file.path)) {
                skipped.push(SkippedSource {
                    reason: format!(
                        "line {} looks like a secret (rule {}), which a Project's history would \
                         keep. Take it out, or put `{ALLOW}` on that line if it is none",
                        secret.line, secret.rule
                    ),
                    source: file.path,
                    document: None,
                });
                continue;
            }
            let read = draft(&file.path, &file.text, request.kind)
                .map_err(|error| OpsError::InvalidInput(format!("{}: {error}", file.path)))?;
            if read.kind == Kind::Journal && read.body.trim().is_empty() {
                skipped.push(SkippedSource {
                    source: file.path,
                    reason: "there is nothing in it to make a Journal Entry of".to_owned(),
                    document: None,
                });
                continue;
            }
            hashes.insert(file.path, file.hash);
            drafts.push(read);
        }

        let earlier: Vec<Earlier> = records
            .iter()
            .filter(|record| live(record).is_some())
            .map(|record| Earlier {
                path: record.path.clone(),
                doc: record.doc,
            })
            .collect();
        let planned = plan(drafts, &earlier, state);

        // What a link to each imported file now names.
        let mut names: BTreeMap<String, String> = records
            .iter()
            .filter_map(|record| Some((record.path.clone(), name_of(live(record)?))))
            .collect();
        for file in &planned {
            names.insert(
                file.draft.path.clone(),
                format!("{}/{}", file.draft.kind, file.slug),
            );
        }
        let repo = repo.clone();
        let resource = format!("{RESOURCE_SCHEME}{id}/");
        let ready = tokio::task::spawn_blocking(move || {
            planned
                .into_iter()
                .map(|planned| {
                    let path = &planned.draft.path;
                    let (body, links) = relink(&repo, &resource, &names, &planned.draft);
                    repo_references(&body)
                        .map_err(|error| OpsError::InvalidInput(format!("{path}: {error}")))?;
                    let hash = hashes.get(path).cloned().unwrap_or_default();
                    Ok(Ready {
                        planned,
                        body,
                        links,
                        hash,
                    })
                })
                .collect::<Result<Vec<_>>>()
        })
        .await??;
        Ok(Batch {
            ready,
            skipped,
            held,
            rule_problems: secrets.problems,
        })
    }
}

/// The files the paths name, each once and in order. Directories are searched for `*.md`
/// files that git does not ignore.
fn gather(repo: &Repo, base: &Path, paths: &[String]) -> Result<(Vec<Found>, Vec<SkippedSource>)> {
    let unreadable = |path: &Path, error: std::io::Error| {
        OpsError::InvalidInput(format!("cannot read {}: {error}", path.display()))
    };
    let root = repo
        .root()
        .canonicalize()
        .map_err(|error| unreadable(repo.root(), error))?;
    // Whether each file was named itself, rather than found in a directory.
    let mut files: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for path in paths {
        let full = base.join(path);
        let found = full
            .symlink_metadata()
            .map_err(|error| unreadable(&full, error))?;
        // A link is judged by where it is, not by where it leads.
        let full = match (full.parent(), full.file_name()) {
            (Some(parent), Some(name)) if found.is_symlink() => parent
                .canonicalize()
                .map_err(|error| unreadable(parent, error))?
                .join(name),
            _ => full
                .canonicalize()
                .map_err(|error| unreadable(&full, error))?,
        };
        let relative = full.strip_prefix(&root).map_err(|_| {
            OpsError::InvalidInput(format!(
                "{path} is outside the repository at {}",
                root.display()
            ))
        })?;
        if found.is_dir() {
            for file in repo.list_files(relative)? {
                if file
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
                {
                    files.entry(file).or_insert(false);
                }
            }
        } else {
            files.insert(relative.to_owned(), true);
        }
    }

    let mut found = Vec::new();
    let mut skipped = Vec::new();
    for (file, named) in files {
        let skip = |reason: &str| SkippedSource {
            source: file.display().to_string(),
            reason: reason.to_owned(),
            document: None,
        };
        let full = root.join(&file);
        let metadata = match full.symlink_metadata() {
            Ok(metadata) => metadata,
            // Deleted, but git still tracks it.
            Err(error) if !named && error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(unreadable(&full, error)),
        };
        if !metadata.is_file() {
            skipped.push(skip("not a regular file"));
            continue;
        }
        let Some(path) = file.to_str() else {
            skipped.push(skip("its name is not UTF-8"));
            continue;
        };
        // Hashed first: a file that changes in between is then kept by `--remove`.
        let Some(hash) = repo.hash_object(path)? else {
            skipped.push(skip("not a regular file"));
            continue;
        };
        match String::from_utf8(std::fs::read(&full).map_err(|error| unreadable(&full, error))?) {
            Ok(text) => found.push(Found {
                path: path.to_owned(),
                text,
                hash,
            }),
            Err(_) => skipped.push(skip("not UTF-8 text")),
        }
    }
    Ok((found, skipped))
}

/// Every file that has been imported into the Project, going by the envelopes.
async fn records(project: &Project, state: &ProjectState) -> Result<Vec<Record>> {
    let revisions: Vec<(DocId, RevId, _)> = state
        .documents()
        .flat_map(|document| {
            // Only a Journal can be imported into more than once.
            let count = match document.kind {
                Kind::Journal => document.revisions.len(),
                _ => 1,
            };
            document
                .revisions
                .iter()
                .take(count)
                .map(|record| (document.id, record.rev, record.seq))
        })
        .collect();
    let seqs: Vec<_> = revisions.iter().map(|&(_, _, seq)| seq).collect();
    let entries = project.entries(&seqs).await?;
    Ok(revisions
        .into_iter()
        .zip(entries)
        .filter_map(|((doc, rev, _), entry)| {
            let source = entry.envelope.imported?;
            Some(Record {
                path: source.path,
                hash: source.hash,
                doc,
                rev,
            })
        })
        .collect())
}

/// Points the relative links of a body at the Documents of imported files, and at the other
/// files of the repository by Repo References.
fn relink(
    repo: &Repo,
    resource: &str,
    names: &BTreeMap<String, String>,
    draft: &Draft,
) -> (String, Vec<RewrittenLink>) {
    let replacement = |destination: &str| -> std::result::Result<_, std::convert::Infallible> {
        let Some(target) = links::target(&draft.path, destination) else {
            return Ok(None);
        };
        let fragment = target
            .fragment
            .map(|fragment| format!("#{fragment}"))
            .unwrap_or_default();
        if !target.directory
            && let Some(name) = names.get(&target.path)
        {
            return Ok(Some(format!("{resource}{name}{fragment}")));
        }
        let Ok(found) = repo.root().join(&target.path).metadata() else {
            return Ok(None);
        };
        // A Repo Reference ends its path at the first '#'.
        if target.path.contains('#') {
            return Ok(None);
        }
        let path = match target.path.as_str() {
            "" => ".".to_owned(),
            path if found.is_dir() => format!("{path}/"),
            path => path.to_owned(),
        };
        Ok(Some(format!("repo:{path}{fragment}")))
    };
    match links::rewrite(&draft.body, replacement) {
        Ok(rewritten) => rewritten,
        Err(never) => match never {},
    }
}

/// How a file of the plan is reported.
fn item(file: &Ready, all: &[Ready], state: &ProjectState) -> ImportItem {
    let planned = &file.planned;
    let supersedes = planned.supersedes.and_then(|older| match older {
        Older::Planned(index) => all
            .get(index)
            .map(|older| format!("{}/{}", older.planned.draft.kind, older.planned.slug)),
        Older::Existing(doc) => state.document(doc).map(name_of),
    });
    ImportItem {
        source: planned.draft.path.clone(),
        kind: planned.draft.kind,
        document: format!("{}/{}", planned.draft.kind, planned.slug),
        title: match planned.draft.kind {
            Kind::Journal => planned.slug.to_string(),
            _ => planned.draft.title.clone(),
        },
        status: planned.status,
        aliases: planned.aliases.clone(),
        supersedes,
        links: file.links.clone(),
        notes: planned.draft.notes.clone(),
        id: None,
        committed: None,
    }
}

/// What git knows about a file, to be recorded in place of who is importing it. An ADR's
/// own `date` is when it was decided, so that is what it is dated.
fn provenance(
    repo: &Repo,
    importer: Author,
    path: String,
    date: Option<Timestamp>,
    hash: String,
) -> Result<Provenance> {
    let last = repo.last_commit(&path)?;
    let at = match (date, &last) {
        (Some(date), _) => date,
        (None, Some(commit)) => Timestamp::from_second(commit.at).map_err(|error| {
            OpsError::InvalidInput(format!(
                "{path}: the date of commit {} is out of range: {error}",
                commit.sha
            ))
        })?,
        (None, None) => Timestamp::now(),
    };
    Ok(Provenance {
        author: last.as_ref().map_or(importer, |commit| Author {
            name: commit.author.name.clone(),
            email: commit.author.email.clone(),
        }),
        at,
        dirty: repo.is_dirty(&path)?,
        source: ImportSource {
            commit: last.map(|commit| commit.sha),
            path,
            hash,
        },
    })
}

/// Commits one file. `written` holds the Documents of the files before it in the plan.
async fn commit(
    project: &Project,
    context: &WriteContext,
    repo: &Repo,
    file: &Ready,
    written: &[DocId],
) -> Result<Committed> {
    let planned = &file.planned;
    let from = {
        let (repo, importer) = (repo.clone(), context.author.clone());
        let (path, date) = (planned.draft.path.clone(), planned.draft.date);
        let hash = file.hash.clone();
        tokio::task::spawn_blocking(move || provenance(&repo, importer, path, date, hash)).await??
    };
    let committed: std::result::Result<Committed, ProjectError> =
        if planned.draft.kind == Kind::Journal {
            let entry = NewEntry {
                journal: Some(DocRef::Slug(Kind::Journal, planned.slug.clone())),
                body: file.body.clone(),
                tags: planned.draft.tags.clone(),
                corrects: None,
            };
            project.import_entry(context, entry, from).await
        } else {
            let supersedes = planned.supersedes.and_then(|older| match older {
                Older::Planned(index) => written.get(index).copied(),
                Older::Existing(doc) => Some(doc),
            });
            let new = NewDocument {
                kind: planned.draft.kind,
                slug: planned.slug.clone(),
                title: planned.draft.title.clone(),
                tags: planned.draft.tags.clone(),
                body: file.body.clone(),
                adr_status: planned.status,
                supersedes: supersedes.map(DocRef::Id),
            };
            project
                .import_document(context, new, &planned.aliases, from)
                .await
        };
    Ok(committed?)
}

/// Deletes the files that still hold what was imported, and says which could not be.
fn remove(repo: &Repo, files: Vec<(String, String)>) -> (Vec<String>, Vec<(String, String)>) {
    let mut removed = Vec::new();
    let mut kept = Vec::new();
    for (path, hash) in files {
        let outcome = match repo.hash_object(&path) {
            Ok(Some(now)) if now == hash => repo.delete_file(&path).map_err(|e| e.to_string()),
            Ok(_) => Err("it has changed since it was read".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        match outcome {
            Ok(()) => removed.push(path),
            Err(reason) => kept.push((path, reason)),
        }
    }
    removed.sort();
    (removed, kept)
}
