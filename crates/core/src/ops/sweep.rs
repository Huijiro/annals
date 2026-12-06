//! Sweep (spec §12): cleaning a whole Store of what no Change Log needs, on request, and by
//! itself at most once a day per Store on this machine.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use super::engine::Engine;
use super::types::{
    ProjectSweep, StoreInfo, SweepRequest, SweepResponse, SweptRevision, Warning, WarningCode,
};
use super::{OpsError, Result};
use crate::index::sqlite::cache_root;
use crate::project::{Project, ProjectError};
use crate::store::{LAYOUT_VERSION, ProjectId, Store, StoreError, StoreId, SweepReport};

/// How old an unused object must be: a Revision is written before the entry that names it.
const GRACE: Duration = Duration::from_secs(24 * 60 * 60);
const AUTOMATIC_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Where this machine notes when it last swept each Store: `<cache>/annals/sweep/`. `None`
/// without a home directory, and then no Store is swept by itself.
pub(super) fn default_stamps() -> Option<PathBuf> {
    cache_root(env::var_os("XDG_CACHE_HOME"), env::home_dir())
        .map(|cache| cache.join("annals/sweep"))
}

/// What sweeping the Projects of a Store came to.
struct Swept {
    projects: Vec<ProjectSweep>,
    staging_files: Vec<String>,
}

/// One Project that cannot be swept does not keep the others from it.
async fn sweep_projects(
    store: &Arc<dyn Store>,
    dry_run: bool,
) -> std::result::Result<Swept, StoreError> {
    let mut projects = Vec::new();
    // Files outside every Project are found while sweeping each one.
    let mut staging_files = BTreeSet::new();
    for id in store.projects().await? {
        let swept = sweep_project(store.clone(), id.clone(), dry_run).await;
        projects.push(match swept {
            Ok(report) => {
                staging_files.extend(report.staging_files);
                ProjectSweep {
                    project: id,
                    revisions: report
                        .revisions
                        .into_iter()
                        .map(|(document, revision)| SweptRevision { document, revision })
                        .collect(),
                    checkpoints: report.checkpoints,
                    skipped: None,
                    halted: false,
                }
            }
            Err(error) => ProjectSweep {
                project: id,
                revisions: Vec::new(),
                checkpoints: Vec::new(),
                halted: matches!(error, ProjectError::Halted { .. }),
                skipped: Some(error.to_string()),
            },
        });
    }
    Ok(Swept {
        projects,
        staging_files: staging_files.into_iter().collect(),
    })
}

async fn sweep_project(
    store: Arc<dyn Store>,
    id: ProjectId,
    dry_run: bool,
) -> std::result::Result<SweepReport, ProjectError> {
    // Sweeping writes no object, so there is nothing to probe the Store for.
    let project = Project::open_read_only(store, id).await?;
    project.sweep(GRACE, dry_run).await
}

/// Sweeps the Store unless this machine has done so within the last day. Nothing about it
/// fails a request: what goes wrong is returned to be passed on as a warning.
pub(super) async fn automatic(store: &Arc<dyn Store>, stamps: &Path) -> Option<Warning> {
    let stamp = stamp_of(stamps, store.id());
    let problem = match recent(&stamp) {
        Ok(true) => return None,
        Ok(false) => match sweep_projects(store, false).await {
            Ok(swept) => {
                let failed = swept
                    .projects
                    .iter()
                    // A halt is already reported to whoever reads that Project.
                    .filter(|project| !project.halted)
                    .find_map(|project| {
                        let why = project.skipped.as_ref()?;
                        Some(format!("Project {}: {why}", project.project))
                    });
                match record(&stamp) {
                    Ok(()) => failed,
                    Err(error) => Some(cannot_record(&stamp, &error)),
                }
            }
            Err(error) => Some(error.to_string()),
        },
        Err(error) => Some(cannot_record(&stamp, &error)),
    }?;
    Some(Warning::new(
        WarningCode::SweepFailed,
        format!(
            "leftovers in the Store were not all cleaned up, which is harmless for now. \
             `annals store sweep` tries again: {problem}"
        ),
    ))
}

fn stamp_of(stamps: &Path, store: StoreId) -> PathBuf {
    stamps.join(store.to_string())
}

fn cannot_record(stamp: &Path, error: &io::Error) -> String {
    format!(
        "cannot note the time of the last sweep in {}: {error}",
        stamp.display()
    )
}

/// The stamp's own modification time is the record.
fn recent(stamp: &Path) -> io::Result<bool> {
    match fs::metadata(stamp).and_then(|found| found.modified()) {
        // A time in the future (the clock was set back) counts as long ago.
        Ok(at) => Ok(SystemTime::now()
            .duration_since(at)
            .is_ok_and(|age| age < AUTOMATIC_INTERVAL)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn record(stamp: &Path) -> io::Result<()> {
    if let Some(parent) = stamp.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::File::create(stamp)?.set_modified(SystemTime::now())
}

impl Engine {
    /// Sweeps every Project of a Store now: the named one of the User Config, or else the
    /// repository's.
    pub async fn sweep_store(&self, request: SweepRequest) -> Result<SweepResponse> {
        if self.read_only() && !request.dry_run {
            return Err(OpsError::ReadOnly);
        }
        let (url, store) = self
            .existing_store(request.repo_path, request.store)
            .await?;
        let failed = |source| OpsError::Open {
            url: url.clone(),
            source: Box::new(source),
        };
        if store.read_only() {
            return Err(failed(StoreError::NewerLayout {
                found: store.layout_version(),
                supported: LAYOUT_VERSION,
            }));
        }
        let swept = sweep_projects(&store, request.dry_run)
            .await
            .map_err(failed)?;
        let mut warnings: Vec<Warning> = swept
            .projects
            .iter()
            .filter_map(|project| {
                let why = project.skipped.as_ref()?;
                Some(Warning::new(
                    WarningCode::SweepFailed,
                    format!("Project {} was not swept: {why}", project.project),
                ))
            })
            .collect();
        if !request.dry_run
            && let Some(stamps) = &self.settings.sweep_stamps
        {
            let stamp = stamp_of(stamps, store.id());
            if let Err(error) = record(&stamp) {
                warnings.push(Warning::new(
                    WarningCode::SweepFailed,
                    cannot_record(&stamp, &error),
                ));
            }
        }
        Ok(SweepResponse {
            store: StoreInfo {
                id: store.id().to_string(),
                url,
            },
            dry_run: request.dry_run,
            projects: swept.projects,
            staging_files: swept.staging_files,
            warnings,
        })
    }
}
