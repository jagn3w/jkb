//! Where Claude Code's agents work: its agent worktrees, its sandbox's scratch root, and the
//! directories an agent edits without being asked.

use std::path::{Path, PathBuf};

use jkb_types::harness::Workspace;

/// Claude Code's places.
pub struct Places;

impl Workspace for Places {
    /// `<repo>/.claude/worktrees`: Claude Code puts every agent worktree there, as `agent-<id>`.
    fn agent_worktree_root(&self, repo: &Path) -> Option<PathBuf> {
        Some(repo.join(".claude").join("worktrees"))
    }

    /// `/tmp/claude-<uid>`: the `TMPDIR` Claude Code's Linux sandbox gives every sandboxed command,
    /// where the session scratchpads live too.
    fn scratch_root(&self, uid: u32) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/tmp/claude-{uid}")))
    }

    /// The memory store (`~/.jkb/claude-memory`) and plan mode's files (`~/.claude/plans`).
    fn edit_allow_roots(&self, home: &Path) -> Vec<PathBuf> {
        vec![home.join(".jkb/claude-memory"), home.join(".claude/plans")]
    }
}
