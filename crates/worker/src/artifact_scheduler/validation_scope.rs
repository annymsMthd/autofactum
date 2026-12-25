//! Admission uses operator-granted paths, never a producer's claimed file types.
#[derive(Clone, Copy)]
pub(super) enum Scope {
    Frontend,
    #[cfg(test)]
    LegacyDocs,
}

impl Scope {
    pub(super) fn covers<'a>(self, paths: impl IntoIterator<Item = &'a str>) -> bool {
        let mut paths = paths.into_iter().peekable();
        paths.peek().is_some()
            && paths.all(|path| {
                !path.contains(['\\', '\0'])
                    && path.split('/').all(|s| !matches!(s, "" | "." | ".."))
                    && match self {
                        Self::Frontend => path.starts_with("frontend/"),
                        #[cfg(test)]
                        Self::LegacyDocs => path.starts_with("docs/") && path.ends_with(".md"),
                    }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::Scope::*;

    #[test]
    fn issue_83_mixed_scope_cannot_use_a_narrow_validator() {
        // issue-to-pr 4b004a6: sanitized examples of the persisted extensions.
        let paths = [
            "docs/change.md",
            "crates/api/src/lib.rs",
            "migrations/0022.sql",
        ];
        assert!(LegacyDocs.covers([paths[0]]));
        assert!(!LegacyDocs.covers(paths));
        assert!(!Frontend.covers(paths));
        assert!(Frontend.covers(["frontend/src/app.ts"]));
        assert!(!Frontend.covers(["frontend/src/app.ts", paths[2]]));
    }

    #[test]
    fn empty_or_ambiguous_paths_are_not_authorized() {
        assert!(!Frontend.covers([]));
        for path in [
            "frontend/",
            "frontend/../db.sql",
            "frontend//file",
            "frontend/./a",
            "frontend/a\\b",
            "/frontend/a",
        ] {
            assert!(!Frontend.covers([path]));
        }
    }
}
