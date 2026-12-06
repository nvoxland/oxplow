use serde::{Deserialize, Serialize};
use specta::Type;
use thiserror::Error;

use oxplow_app::lsp_installer::LspInstallerError;
use oxplow_app::terminal_sessions::TerminalSessionError;
use oxplow_domain::DomainError;
use oxplow_session::{SessionError, ThreadError};

/// Frontend-facing error envelope.
///
/// All command cores return `Result<T, IpcError>`, and the Tauri
/// `#[tauri::command]` wrappers + the daemon's HTTP routes surface this
/// same shape. Internal errors from the service layer are converted here
/// so the JS side never has to reason about Rust-specific error types.
#[derive(Debug, Clone, Serialize, Deserialize, Type, Error)]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct IpcError {
    pub code: String,
    pub message: String,
    /// Boxed, which keeps the error small (clippy's `result_large_err`).
    pub cause: Option<Box<str>>,
    /// For `INVALID` input, the field it names (a JSON pointer, `/title`),
    /// so a form shows the message under that field.
    #[serde(default)]
    pub field: Option<String>,
    /// For `NEEDS_CONFIRMATION` and `PROPOSED`, what the person is asked
    /// about beyond the command, one line each (the permissions a deploy
    /// adds).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
    /// The detail row of a person's failed command run
    /// (`command_run.id`), so the window's record of the failure
    /// (`oxplow.ui.report_error`) links the run. Set by `dispatch`. Non-zero
    /// (row ids start at 1), which keeps the error small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(type = Option<oxplow_domain::JsNumber>)]
    pub command_run_id: Option<std::num::NonZeroI64>,
}

impl IpcError {
    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            code: "INTERNAL".into(),
            message: msg.into(),
            cause: None,
            field: None,
            details: Vec::new(),
            command_run_id: None,
        }
    }

    pub fn invalid(msg: impl Into<String>) -> Self {
        Self {
            code: "INVALID".into(),
            message: msg.into(),
            cause: None,
            field: None,
            details: Vec::new(),
            command_run_id: None,
        }
    }

    pub fn not_found() -> Self {
        Self {
            code: "NOT_FOUND".into(),
            message: "not found".into(),
            cause: None,
            field: None,
            details: Vec::new(),
            command_run_id: None,
        }
    }

    /// The caller's page load was replaced by a newer one of its device
    /// (`client_reports::devices`): it may ask nothing more.
    pub fn replaced() -> Self {
        Self {
            code: "REPLACED".into(),
            message: oxplow_app::client_reports::devices::Replaced.to_string(),
            cause: None,
            field: None,
            details: Vec::new(),
            command_run_id: None,
        }
    }

    pub fn with_cause(mut self, cause: impl ToString) -> Self {
        self.cause = Some(cause.to_string().into_boxed_str());
        self
    }
}

/// A command-bus refusal keeps its meaning over IPC: unknown → not
/// found, invalid input → `INVALID`, a policy refusal → `DENIED`, a needed
/// confirmation → `NEEDS_CONFIRMATION` (the UI asks the person), an
/// agent-driven run kept for a person → `PROPOSED`, a system outside
/// oxplow that couldn't answer just now → `UNAVAILABLE`, a handler failure
/// → `INTERNAL`.
impl From<oxplow_domain::CommandError> for IpcError {
    fn from(value: oxplow_domain::CommandError) -> Self {
        use oxplow_domain::CommandError as E;
        let message = value.to_string();
        let field = match &value {
            E::Invalid { field, .. } => field.clone(),
            _ => None,
        };
        let details = match &value {
            E::NeedsConfirmation { preview } | E::Proposed { preview, .. } => {
                preview.details.clone()
            }
            _ => Vec::new(),
        };
        let code = match &value {
            E::Unknown { .. } => "NOT_FOUND",
            E::Invalid { .. } => "INVALID",
            E::Denied { .. } => "DENIED",
            E::NeedsConfirmation { .. } => "NEEDS_CONFIRMATION",
            E::Proposed { .. } => "PROPOSED",
            E::Failed { .. } => "INTERNAL",
            E::Unavailable { .. } => "UNAVAILABLE",
            E::Busy { .. } => "BUSY",
        };
        Self {
            code: code.into(),
            message,
            cause: None,
            field,
            details,
            command_run_id: None,
        }
    }
}

impl From<oxplow_domain::filesystem::FsError> for IpcError {
    fn from(value: oxplow_domain::filesystem::FsError) -> Self {
        DomainError::from(value).into()
    }
}

impl From<DomainError> for IpcError {
    fn from(value: DomainError) -> Self {
        match &value {
            DomainError::Invalid(msg) => Self {
                code: "INVALID".into(),
                message: msg.clone(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            DomainError::NotFound => Self::not_found(),
            DomainError::Invariant(msg) => Self {
                code: "INVARIANT".into(),
                message: msg.clone(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            DomainError::Constraint(msg) => Self {
                code: "CONSTRAINT".into(),
                message: msg.clone(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            DomainError::Busy(msg) => Self {
                code: "BUSY".into(),
                message: msg.clone(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            DomainError::Storage(msg) => Self {
                code: "STORAGE".into(),
                message: msg.clone(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
        }
    }
}

impl From<SessionError> for IpcError {
    fn from(value: SessionError) -> Self {
        match &value {
            SessionError::NotARepo(p) => Self {
                code: "NOT_A_REPO".into(),
                message: format!("not a git repo: {}", p.display()),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            SessionError::InWorktree(p) => Self {
                code: "IN_WORKTREE".into(),
                message: format!("workspace is a secondary git worktree: {}", p.display()),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            SessionError::PrimaryExists => Self {
                code: "PRIMARY_EXISTS".into(),
                message: "primary stream already exists".into(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            SessionError::PrimaryMissing => Self {
                code: "PRIMARY_MISSING".into(),
                message: "primary stream missing".into(),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            SessionError::NotAWorktree(p) => Self {
                code: "INVALID".into(),
                message: format!("{} isn't one of this repository's worktrees", p.display()),
                cause: None,
                field: Some("/worktree".into()),
                details: Vec::new(),
                command_run_id: None,
            },
            SessionError::DuplicateWorktreeSlug(slug) => Self {
                code: "DUPLICATE_WORKTREE_SLUG".into(),
                message: format!("worktree slug \"{slug}\" already exists"),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            // A branch or a start point the create can't use: refused at
            // the field that named it, as the command refuses it.
            SessionError::NoSuchBranch(_)
            | SessionError::BranchInUse { .. }
            | SessionError::BranchExists(_)
            | SessionError::BadBranchName(_)
            | SessionError::AlreadyArchived(_)
            | SessionError::UncommittedWork(_)
            | SessionError::UnknownRevision(_) => Self {
                code: "INVALID".into(),
                message: value.to_string(),
                cause: None,
                field: Some(
                    match &value {
                        SessionError::BranchExists(_) | SessionError::BadBranchName(_) => {
                            "/new_branch"
                        }
                        SessionError::UnknownRevision(_) => "/start_point",
                        SessionError::AlreadyArchived(_) | SessionError::UncommittedWork(_) => {
                            "/stream"
                        }
                        _ => "/existing_branch",
                    }
                    .into(),
                ),
                details: Vec::new(),
                command_run_id: None,
            },
            SessionError::Vcs(e) => IpcError::from(DomainError::from(e.clone())),
            SessionError::Storage(e) => IpcError::from(e.clone()),
        }
    }
}

impl From<ThreadError> for IpcError {
    fn from(value: ThreadError) -> Self {
        match value {
            ThreadError::NotFound(_) => IpcError::not_found(),
            ThreadError::Closed(id) => Self {
                code: "THREAD_CLOSED".into(),
                message: format!("thread is closed: {id}"),
                cause: None,
                field: None,
                details: Vec::new(),
                command_run_id: None,
            },
            ThreadError::Storage(e) => IpcError::from(e),
        }
    }
}

impl From<TerminalSessionError> for IpcError {
    fn from(value: TerminalSessionError) -> Self {
        match value {
            TerminalSessionError::NotFound(id) => {
                IpcError::invalid(format!("terminal session not found: {id}"))
            }
            TerminalSessionError::Pty(e) => IpcError::internal(e.to_string()),
            TerminalSessionError::InvalidMessage(msg) => IpcError::invalid(msg),
            TerminalSessionError::Base64(msg) => IpcError::invalid(format!("base64: {msg}")),
        }
    }
}

impl From<LspInstallerError> for IpcError {
    fn from(value: LspInstallerError) -> Self {
        IpcError::internal(value.to_string())
    }
}

impl From<oxplow_app::lsp_sessions::LspSessionError> for IpcError {
    fn from(value: oxplow_app::lsp_sessions::LspSessionError) -> Self {
        use oxplow_app::lsp_sessions::LspSessionError;
        match value {
            // NoConfig carries its own self-describing, actionable
            // message (suggested Mason package + fix paths).
            e @ LspSessionError::NoConfig { .. } => IpcError::invalid(e.to_string()),
            e => IpcError::internal(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_sets_internal_code() {
        let e = IpcError::internal("boom");
        assert_eq!(e.code, "INTERNAL");
        assert_eq!(e.message, "boom");
        assert!(e.cause.is_none());
    }

    #[test]
    fn invalid_sets_invalid_code() {
        let e = IpcError::invalid("bad input");
        assert_eq!(e.code, "INVALID");
        assert_eq!(e.message, "bad input");
    }

    #[test]
    fn command_errors_keep_their_meaning_over_ipc() {
        use oxplow_domain::CommandError as E;
        let code = |e: E| IpcError::from(e).code;
        assert_eq!(code(E::Unknown { name: "x.y".into() }), "NOT_FOUND");
        assert_eq!(
            code(E::Invalid {
                field: None,
                message: "m".into()
            }),
            "INVALID"
        );
        assert_eq!(code(E::Denied { reason: "r".into() }), "DENIED");
        assert_eq!(
            code(E::Failed {
                message: "db".into()
            }),
            "INTERNAL"
        );
    }

    #[test]
    fn not_found_factory() {
        let e = IpcError::not_found();
        assert_eq!(e.code, "NOT_FOUND");
        assert_eq!(e.message, "not found");
    }

    #[test]
    fn with_cause_attaches_string() {
        let inner = std::io::Error::other("io fault");
        let e = IpcError::internal("wrapped").with_cause(inner);
        assert_eq!(e.cause.as_deref(), Some("io fault"));
    }

    #[test]
    fn from_domain_invalid_uses_invalid_code() {
        let e: IpcError = DomainError::Invalid("bad".into()).into();
        assert_eq!(e.code, "INVALID");
        assert_eq!(e.message, "bad");
    }

    #[test]
    fn from_domain_not_found_maps_to_not_found() {
        let e: IpcError = DomainError::NotFound.into();
        assert_eq!(e.code, "NOT_FOUND");
    }

    #[test]
    fn from_domain_invariant_uses_invariant_code() {
        let e: IpcError = DomainError::Invariant("rule".into()).into();
        assert_eq!(e.code, "INVARIANT");
    }

    #[test]
    fn from_domain_storage_variants_use_dedicated_codes() {
        let e: IpcError = DomainError::Constraint("dup".into()).into();
        assert_eq!(e.code, "CONSTRAINT");
        let e: IpcError = DomainError::Busy("locked".into()).into();
        assert_eq!(e.code, "BUSY");
        let e: IpcError = DomainError::Storage("io".into()).into();
        assert_eq!(e.code, "STORAGE");
    }

    #[test]
    fn from_session_not_a_repo_maps() {
        let e: IpcError = SessionError::NotARepo("/no/such".into()).into();
        assert_eq!(e.code, "NOT_A_REPO");
        assert!(e.message.contains("/no/such"));
    }

    #[test]
    fn from_session_primary_missing_maps() {
        let e: IpcError = SessionError::PrimaryMissing.into();
        assert_eq!(e.code, "PRIMARY_MISSING");
    }

    #[test]
    fn ipc_error_serde_round_trips() {
        let e = IpcError::internal("hi").with_cause("inner");
        let json = serde_json::to_string(&e).unwrap();
        let back: IpcError = serde_json::from_str(&json).unwrap();
        assert_eq!(back.code, "INTERNAL");
        assert_eq!(back.message, "hi");
        assert_eq!(back.cause.as_deref(), Some("inner"));
    }

    #[test]
    fn from_session_in_worktree_maps_with_path_in_message() {
        let e: IpcError =
            SessionError::InWorktree(std::path::PathBuf::from("/wt/secondary")).into();
        assert_eq!(e.code, "IN_WORKTREE");
        assert!(e.message.contains("/wt/secondary"), "msg: {}", e.message);
    }

    #[test]
    fn from_session_primary_exists_maps() {
        let e: IpcError = SessionError::PrimaryExists.into();
        assert_eq!(e.code, "PRIMARY_EXISTS");
    }

    #[test]
    fn from_session_duplicate_slug_includes_slug() {
        let e: IpcError = SessionError::DuplicateWorktreeSlug("feature".into()).into();
        assert_eq!(e.code, "DUPLICATE_WORKTREE_SLUG");
        assert!(e.message.contains("feature"), "msg: {}", e.message);
    }

    #[test]
    fn from_session_storage_passes_through_domain_mapping() {
        // Storage(NotFound) should land as NOT_FOUND, not GIT.
        let e: IpcError = SessionError::Storage(DomainError::NotFound).into();
        assert_eq!(e.code, "NOT_FOUND");
    }

    #[test]
    fn from_thread_error_not_found_maps_to_not_found() {
        let e: IpcError = ThreadError::NotFound(oxplow_domain::ThreadId::new(1)).into();
        assert_eq!(e.code, "NOT_FOUND");
    }

    #[test]
    fn from_thread_error_closed_uses_dedicated_code() {
        let id = oxplow_domain::ThreadId::new(2);
        let e: IpcError = ThreadError::Closed(id).into();
        assert_eq!(e.code, "THREAD_CLOSED");
        assert!(e.message.contains(&id.to_string()), "msg: {}", e.message);
    }

    #[test]
    fn from_thread_error_storage_passes_through() {
        let e: IpcError = ThreadError::Storage(DomainError::Invariant("oops".into())).into();
        assert_eq!(e.code, "INVARIANT");
        assert_eq!(e.message, "oops");
    }

    #[test]
    fn ipc_error_display_uses_message() {
        // The Error/Display impl drives logging — make sure the
        // human-readable message round-trips, not Debug-formatted noise.
        let e = IpcError::invalid("user-friendly message");
        assert_eq!(format!("{e}"), "user-friendly message");
    }
}
