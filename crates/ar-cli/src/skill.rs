//! `aroute skill` — the public `router-ops` skill, embedded in the binary.
//!
//! The skill payload lives in `skills/router-ops/` at the repository root and
//! is compiled in with `include_str!`, so `aroute skill` works from any
//! install — no checkout, no network, no version drift between the binary and
//! the docs it ships. `install` writes the same bytes to an agent-skills
//! directory (`~/.agents/skills`, `.claude/skills`, ...), which is the only
//! way harnesses that read skills from disk see it.
//!
//! Personal operator detail is deliberately *not* in this payload: hosts,
//! lane rosters, consumer paths and key counts live in the private overlay
//! (`~/.config/ar/ops-overlay/`), which `SKILL.md` describes how to append as
//! a data layer. One skill name, zero shadowing.

use std::path::PathBuf;

use clap::{Args, Subcommand};

use crate::cli::Cli;
use crate::commands::fail;

/// The skill's entrypoint, embedded at build time.
const SKILL_MD: &str = include_str!("../../../skills/router-ops/SKILL.md");

/// Every file the skill ships, as `(path relative to skills/router-ops/, bytes)`.
const FILES: &[(&str, &str)] = &[
    ("SKILL.md", SKILL_MD),
    (
        "references/aroute-cli.md",
        include_str!("../../../skills/router-ops/references/aroute-cli.md"),
    ),
    (
        "references/operator-rules.md",
        include_str!("../../../skills/router-ops/references/operator-rules.md"),
    ),
    (
        "references/stack-reproposal-protocol.md",
        include_str!("../../../skills/router-ops/references/stack-reproposal-protocol.md"),
    ),
    (
        "references/code-deploy.md",
        include_str!("../../../skills/router-ops/references/code-deploy.md"),
    ),
    (
        "references/error-taxonomy.md",
        include_str!("../../../skills/router-ops/references/error-taxonomy.md"),
    ),
];

/// The skill directory name under the install root.
const SKILL_DIR: &str = "router-ops";

/// Options for `aroute skill`.
#[derive(Debug, Args)]
pub struct SkillArgs {
    #[command(subcommand)]
    pub command: SkillCommand,
}

/// Subcommands of `aroute skill`.
#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    /// List the skills embedded in this binary.
    ///
    /// Examples:
    ///   aroute skill list
    ///   aroute skill list --json
    #[command(verbatim_doc_comment)]
    List(SkillListArgs),

    /// Print one embedded skill file to stdout.
    ///
    /// `--file` is a path relative to the skill root: `SKILL.md` (the
    /// default), or a reference like `references/operator-rules.md`. Only
    /// files the binary actually embeds can be printed — the allowlist is the
    /// [`FILES`] table, so a traversal path is refused by construction.
    ///
    /// Examples:
    ///   aroute skill print
    ///   aroute skill print --file references/error-taxonomy.md
    #[command(verbatim_doc_comment)]
    Print(SkillPrintArgs),

    /// Install the embedded skill into an agent-skills directory.
    ///
    /// Writes `router-ops/` under `--dir` (default `~/.agents/skills`),
    /// creating directories as needed. Existing files are overwritten with
    /// the embedded bytes — the binary is the source of truth, so re-running
    /// after an upgrade is the update path.
    ///
    /// Examples:
    ///   aroute skill install
    ///   aroute skill install --dir ~/.claude/skills
    #[command(verbatim_doc_comment)]
    Install(SkillInstallArgs),
}

/// Options for `aroute skill list`.
#[derive(Debug, Args)]
pub struct SkillListArgs {
    /// Emit the listing as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Options for `aroute skill print`.
#[derive(Debug, Args)]
pub struct SkillPrintArgs {
    /// File to print, relative to the skill root. Default `SKILL.md`.
    #[arg(long, default_value = "SKILL.md", value_name = "PATH")]
    pub file: String,
}

/// Options for `aroute skill install`.
#[derive(Debug, Args)]
pub struct SkillInstallArgs {
    /// Skills root to install under; `router-ops/` is created inside it.
    /// Default `~/.agents/skills`.
    #[arg(long, value_name = "PATH")]
    pub dir: Option<PathBuf>,
}

/// Runs `aroute skill`.
pub fn run(_cli: &Cli, args: &SkillArgs) -> anyhow::Result<()> {
    match &args.command {
        SkillCommand::List(a) => list(a),
        SkillCommand::Print(a) => print(a),
        SkillCommand::Install(a) => install(a),
    }
}

fn list(args: &SkillListArgs) -> anyhow::Result<()> {
    if args.json {
        println!(
            "{}",
            serde_json::json!({
                "skills": [{
                    "name": SKILL_DIR,
                    "files": FILES.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
                }]
            })
        );
        return Ok(());
    }
    println!("{SKILL_DIR}");
    for (path, _) in FILES {
        println!("  {path}");
    }
    Ok(())
}

fn print(args: &SkillPrintArgs) -> anyhow::Result<()> {
    let normalized = args.file.trim_start_matches("./");
    let (_, body) = FILES
        .iter()
        .find(|(path, _)| *path == normalized)
        .ok_or_else(|| {
            fail(
                format!("no embedded file {normalized:?} in skill {SKILL_DIR}"),
                format!("run `aroute skill list` — valid files: {}", file_list()),
            )
        })?;
    print!("{body}");
    if !body.ends_with('\n') {
        println!();
    }
    Ok(())
}

fn install(args: &SkillInstallArgs) -> anyhow::Result<()> {
    let root = args.dir.clone().map_or_else(default_skills_dir, Ok)?;
    let target = root.join(SKILL_DIR);
    for (rel, body) in FILES {
        let dest = target.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                fail(
                    format!("cannot create {}: {e}", parent.display()),
                    "check the directory permissions or pass --dir PATH",
                )
            })?;
        }
        std::fs::write(&dest, body).map_err(|e| {
            fail(
                format!("cannot write {}: {e}", dest.display()),
                "check the directory permissions or pass --dir PATH",
            )
        })?;
        println!("wrote {}", dest.display());
    }
    println!("installed {SKILL_DIR} under {}", root.display());
    Ok(())
}

fn default_skills_dir() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| fail("$HOME is not set", "pass --dir PATH explicitly"))?;
    Ok(home.join(".agents/skills"))
}

fn file_list() -> String {
    FILES
        .iter()
        .map(|(p, _)| format!("{p:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_skill_md_has_frontmatter_name() {
        assert!(SKILL_MD.starts_with("---"), "SKILL.md must start with frontmatter");
        assert!(SKILL_MD.contains("name: router-ops"), "skill name: {SKILL_MD:.80}");
    }

    #[test]
    fn every_reference_is_embedded() {
        for name in [
            "references/aroute-cli.md",
            "references/operator-rules.md",
            "references/stack-reproposal-protocol.md",
            "references/code-deploy.md",
            "references/error-taxonomy.md",
        ] {
            assert!(
                FILES.iter().any(|(p, _)| *p == name),
                "missing embedded file {name}"
            );
        }
    }

    #[test]
    fn print_refuses_a_path_outside_the_allowlist() {
        let args = SkillPrintArgs {
            file: "../../etc/passwd".to_owned(),
        };
        assert!(print(&args).is_err());
    }

    #[test]
    fn install_writes_the_full_tree_to_a_tempdir() {
        let dir = std::env::temp_dir().join(format!("aroute-skill-{}", std::process::id()));
        let args = SkillInstallArgs {
            dir: Some(dir.clone()),
        };
        install(&args).expect("install");
        for (rel, body) in FILES {
            let written = dir.join(SKILL_DIR).join(rel);
            assert_eq!(
                std::fs::read_to_string(&written).expect("written"),
                *body,
                "{rel} bytes differ"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn print_defaults_to_skill_md() {
        let args = SkillPrintArgs {
            file: "SKILL.md".to_owned(),
        };
        // Printing goes to stdout; reaching Ok(()) is the assertion that the
        // allowlist resolved the default file.
        print(&args).expect("print");
    }
}
