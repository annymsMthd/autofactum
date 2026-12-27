//! Admission uses operator-granted paths and a pinned workflow capability,
//! never a producer's claimed file types or commands.
use super::{provision::CREATE_PAIR_PATHS, *};
use autofactum_script_runner::CandidateProfile;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Capability {
    /// Compatibility for existing exact-path fixtures. It deliberately does
    /// not admit a recognized documentation, frontend, Rust, or SQL path.
    #[default]
    LegacyV1,
    DocsV1,
    FrontendV1,
    RustSqlV1,
}

impl Capability {
    pub(super) fn default_grant(bundle: &WorkflowBundle, docker_review: bool) -> Self {
        if historical_issue_to_pr(bundle) {
            Self::DocsV1
        } else if docker_review {
            Self::FrontendV1
        } else {
            Self::LegacyV1
        }
    }

    fn workflow(bundle: &WorkflowBundle, docker_review: bool) -> Option<Self> {
        let declared = bundle
            .workflow
            .metadata
            .annotations
            .get("autofactum.dev/candidate-validation")
            .map(String::as_str);
        if historical_issue_to_pr(bundle) {
            return match (docker_review, declared) {
                (false, None | Some("docs-v1")) => Some(Self::DocsV1),
                _ => None,
            };
        }
        if docker_review {
            return match declared {
                None | Some("frontend-v1") => Some(Self::FrontendV1),
                Some("rust-sql-v1")
                    if isolated_docker_workflow(bundle) && !docker_review_workflow(bundle) =>
                {
                    Some(Self::RustSqlV1)
                }
                _ => None,
            };
        }
        match declared {
            None | Some("legacy-v1") => Some(Self::LegacyV1),
            Some("docs-v1") => Some(Self::DocsV1),
            _ => None,
        }
    }

    fn required_profile(self) -> CandidateProfileIdentity {
        match self {
            Self::LegacyV1 | Self::DocsV1 | Self::FrontendV1 => {
                CandidateProfile::Lightweight.identity()
            }
            Self::RustSqlV1 => CandidateProfile::RustSql.identity(),
        }
    }

    pub(super) fn preflight<'a>(
        self,
        bundle: &WorkflowBundle,
        docker_review: bool,
        profile: &CandidateProfileIdentity,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        self.scope_matches(bundle, docker_review, paths)
            && self.profile_matches(profile)
            && (profile.is_admitted() || self == Self::RustSqlV1)
    }

    pub(super) fn scope_matches<'a>(
        self,
        bundle: &WorkflowBundle,
        docker_review: bool,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        Self::workflow(bundle, docker_review) == Some(self) && self.covers_pinned(bundle, paths)
    }

    pub(super) fn profile_matches(self, profile: &CandidateProfileIdentity) -> bool {
        self.required_profile() == *profile
    }

    pub(super) fn is_create_pair(self, bundle: &WorkflowBundle) -> bool {
        self == Self::RustSqlV1
            && Self::workflow(bundle, true) == Some(self)
            && bundle
                .workflow
                .metadata
                .annotations
                .get(LITELLM_PRODUCER_ANNOTATION)
                .is_some_and(|value| value == "create-pair-v1")
            && matches!(route(bundle), Ok(Some((_, test)))
                if bundle.workflow.spec.nodes.len() == 3 && candidate_pr_node(bundle, test).is_some())
    }

    /// Apply the exact exception to both intake and the prepared changed files.
    pub(super) fn covers_pinned<'a>(
        self,
        bundle: &WorkflowBundle,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        if self.is_create_pair(bundle) {
            let mut paths = paths.into_iter();
            matches!((paths.next(), paths.next(), paths.next()),
                (Some(first), Some(second), None)
                    if [first, second] == CREATE_PAIR_PATHS || [second, first] == CREATE_PAIR_PATHS)
        } else {
            self.covers(paths)
        }
    }

    /// Ordinary capability scope, with no create-pair exception.
    pub(super) fn covers<'a>(self, paths: impl IntoIterator<Item = &'a str>) -> bool {
        let mut paths = paths.into_iter().peekable();
        paths.peek().is_some()
            && paths.all(|path| {
                valid_path(path)
                    && (self != Self::RustSqlV1
                        || !path.ends_with(".sql")
                        || path
                            .strip_prefix("crates/storage/migrations/")
                            .is_some_and(|name| !name.contains('/')))
                    && (self != Self::DocsV1 || !path.starts_with("docs/."))
                    && matches!(
                        (self, category(path)),
                        (Self::LegacyV1, Category::Other)
                            | (Self::DocsV1, Category::Docs)
                            | (Self::FrontendV1, Category::Frontend)
                            | (
                                Self::RustSqlV1,
                                Category::Docs | Category::Rust | Category::Sql
                            )
                    )
            })
    }
}

#[derive(Clone, Copy)]
enum Category {
    Docs,
    Frontend,
    Rust,
    Sql,
    Other,
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

fn category(path: &str) -> Category {
    let basename = path.rsplit('/').next().expect("validated nonempty path");
    if path.ends_with(".sql") {
        Category::Sql
    } else if path.ends_with(".rs")
        || path.starts_with(".cargo/")
        || path.contains("/.cargo/")
        || matches!(basename, "Cargo.toml" | "Cargo.lock")
        || basename.starts_with("rust-toolchain")
    {
        Category::Rust
    } else if path.starts_with("frontend/") {
        Category::Frontend
    } else if path.starts_with("docs/") && path.ends_with(".md") {
        Category::Docs
    } else {
        Category::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn bundle(validation: Option<&str>) -> WorkflowBundle {
        let annotation = validation
            .map(|value| format!("    autofactum.dev/candidate-validation: {value}\n"))
            .unwrap_or_default();
        WorkflowBundle::parse(
            &format!(
                "apiVersion: autofactum.dev/v1alpha1\nkind: Workflow\nmetadata:\n  name: scope\n  annotations:\n{annotation}    autofactum.dev/candidate-test: test\nspec:\n  nodes:\n    - id: implement\n      machine: openclaw.a2a\n      prompt: {{inline: implement}}\n      output: {{schema: {{inline: {{type: object}}}}}}\n    - id: test\n      machine: script.shell\n      needs: [implement]\n      script: {{source: {{inline: echo}}}}\n      output: {{schema: {{inline: {{type: object}}}}}}\n"
            ),
            BTreeMap::new(),
            WorkflowSource {
                repository: "fixture/workflow".into(),
                commit: "a".repeat(40),
                path: "workflow.yaml".into(),
            },
        )
        .unwrap()
    }

    #[test]
    fn issue_83_docs_validator_is_rejected_before_producer_dispatch() {
        // Sanitized persisted extensions from issue-to-PR Run 95868639.
        let paths = [
            "docs/change.md",
            "crates/api/src/lib.rs",
            "crates/storage/migrations/0022.sql",
        ];
        let lightweight = CandidateProfile::Lightweight.identity();
        assert!(!Capability::LegacyV1.preflight(&bundle(None), false, &lightweight, paths,));
        assert!(!Capability::DocsV1.preflight(
            &bundle(Some("docs-v1")),
            false,
            &lightweight,
            paths,
        ));
    }

    #[test]
    fn pinned_capability_and_installed_profile_must_both_match() {
        let lightweight = CandidateProfile::Lightweight.identity();
        assert!(Capability::DocsV1.preflight(
            &bundle(Some("docs-v1")),
            false,
            &lightweight,
            ["docs/change.md"],
        ));
        assert!(!Capability::RustSqlV1.preflight(
            &bundle(Some("rust-sql-v1")),
            false,
            &CandidateProfile::Build.identity(),
            [
                "crates/api/src/lib.rs",
                "crates/storage/migrations/0023.sql"
            ],
        ));
    }

    #[test]
    fn mixed_descriptor_is_operator_only_and_requires_the_exact_scope() {
        let mut pinned = bundle(Some("rust-sql-v1"));
        let profile = CandidateProfile::RustSql.identity();
        let paths = [
            "crates/api/src/lib.rs",
            "crates/storage/migrations/0023.sql",
        ];
        assert!(!profile.is_admitted());
        assert!(!CandidateProfile::Build.identity().is_admitted());
        assert!(!Capability::RustSqlV1.preflight(&pinned, false, &profile, paths));
        pinned
            .workflow
            .metadata
            .annotations
            .insert(ISOLATED_DOCKER_ANNOTATION.into(), "v1".into());
        assert!(Capability::RustSqlV1.preflight(&pinned, true, &profile, paths));
        assert!(!Capability::RustSqlV1.preflight(
            &pinned,
            true,
            &CandidateProfile::Build.identity(),
            paths
        ));
        assert!(!Capability::RustSqlV1.covers(["elsewhere/schema.sql"]));
        assert!(!Capability::RustSqlV1.preflight(&pinned, true, &profile, CREATE_PAIR_PATHS));
        assert!(!Capability::RustSqlV1.covers_pinned(&pinned, CREATE_PAIR_PATHS));
        assert!(!Capability::RustSqlV1.covers([
            "crates/storage/tests/receipt_shape.rs",
            "crates/storage/tests/fixtures/other.sql",
        ]));
    }

    #[test]
    fn producer_output_cannot_broaden_a_narrow_scope() {
        assert!(Capability::DocsV1.covers(["docs/change.md"]));
        assert!(
            !Capability::DocsV1.covers(["docs/change.md", "crates/storage/migrations/0023.sql",])
        );
        assert!(Capability::FrontendV1.covers(["frontend/src/app.ts"]));
        assert!(!Capability::FrontendV1.covers(["frontend/../db.sql"]));
        assert!(!Capability::LegacyV1.covers(["crates/api/Cargo.toml"]));
        assert!(!Capability::FrontendV1.covers(["frontend/schema.sql"]));
        assert!(!Capability::FrontendV1.covers(["frontend/.cargo/config.toml"]));
        assert!(!Capability::LegacyV1.covers(["crates/api/.cargo/config.toml"]));
    }
}
