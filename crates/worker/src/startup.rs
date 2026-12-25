use std::{ffi::OsStr, fs, path::Path};

use anyhow::{Result, ensure};

const PR_ONLY_DATABASE_CHECK: &str = "
    SELECT
        EXISTS (SELECT FROM github_merge_app_connections)
        OR EXISTS (SELECT FROM github_merge_app_candidates)
        OR EXISTS (
            SELECT FROM github_merge_app_setup_states
            WHERE consumed_at IS NULL AND expires_at > now()
        ),
        EXISTS (SELECT FROM github_merge_executions WHERE status NOT IN ('succeeded', 'failed'))
        OR EXISTS (
            SELECT FROM workflow_runs AS run
            JOIN blueprint_versions AS blueprint ON blueprint.id = run.blueprint_version_id
            WHERE run.status NOT IN ('succeeded', 'failed', 'cancelled')
            AND (
                blueprint.definition @> '{\"workflow\": {\"spec\": {\"nodes\": [{\"machine\": \"github.merge\"}]}}}'
                OR blueprint.definition @> '{\"spec\": {\"nodes\": [{\"machine\": \"github.merge\"}]}}'
                OR blueprint.definition @> '{\"nodes\": [{\"machine\": \"github.merge\"}]}'
            )
        )
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerMode {
    Standard,
    IsolatedPrOnly,
}

impl WorkerMode {
    pub(crate) fn parse(value: Option<&OsStr>) -> Result<Self> {
        match value.map(OsStr::to_str) {
            None | Some(Some("0")) => Ok(Self::Standard),
            Some(Some("1")) => Ok(Self::IsolatedPrOnly),
            _ => anyhow::bail!("AUTOFACUM_ISOLATED_PR_ONLY must be 0 or 1"),
        }
    }

    pub(crate) fn validate_state(self, state_directory: &Path) -> Result<()> {
        if self == Self::Standard {
            return Ok(());
        }
        ensure!(
            state_directory.is_absolute()
                && fs::symlink_metadata(state_directory).is_ok_and(|info| info.is_dir()),
            "isolated PR-only worker requires an existing absolute private state directory"
        );
        let secrets = state_directory.join("secrets");
        match fs::symlink_metadata(&secrets) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(info) if info.is_dir() => {}
            _ => anyhow::bail!("isolated PR-only worker cannot verify its secrets directory"),
        }
        let entries = fs::read_dir(secrets).map_err(|_| {
            anyhow::anyhow!("isolated PR-only worker cannot verify its secrets directory")
        })?;
        for entry in entries {
            let name = entry
                .map_err(|_| {
                    anyhow::anyhow!("isolated PR-only worker cannot verify its secrets directory")
                })?
                .file_name();
            // Inspect names only, including dangling symlinks and unfinished key rotations.
            ensure!(
                !name.as_encoded_bytes().starts_with(b"github-merge-app."),
                "isolated PR-only worker refuses merge credential files"
            );
        }
        Ok(())
    }

    pub(crate) async fn validate_database(
        self,
        inspect: impl AsyncFnOnce() -> Result<(bool, bool), sqlx::Error>,
    ) -> Result<()> {
        if self == Self::Standard {
            return Ok(());
        }
        let (merge_setup, merge_work) = inspect()
            .await
            .map_err(|_| anyhow::anyhow!("isolated PR-only worker cannot verify database state"))?;
        ensure!(
            !merge_setup,
            "isolated PR-only worker refuses merge App configuration"
        );
        ensure!(
            !merge_work,
            "isolated PR-only worker refuses pending merge work"
        );
        Ok(())
    }

    pub(crate) async fn check_database(self, pool: &sqlx::PgPool) -> Result<()> {
        self.validate_database(async || {
            sqlx::query_as::<_, (bool, bool)>(PR_ONLY_DATABASE_CHECK)
                .fetch_one(pool)
                .await
        })
        .await
    }

    pub(crate) fn merge_lane<T>(self, build: impl FnOnce() -> Result<T>) -> Result<Option<T>> {
        match self {
            Self::Standard => build().map(Some),
            Self::IsolatedPrOnly => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests;
