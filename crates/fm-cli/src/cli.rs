//! コマンドライン引数の定義。
//!
//! サブコマンドは fm が定義する固定のもので、ターゲット名をサブコマンドとしては扱わない。

use clap::{Args, Parser, Subcommand};

use crate::output::ColorChoice;

#[derive(Debug, Parser)]
#[command(name = "fm", version = fm_engine::license::VERSION_TEXT, about = "Flow manager", propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    /// Show the full license texts, including the third-party crates and fonts
    // サブコマンドなしで使うので、引数の解釈より前に main で扱う。ここは `--help` に出すため。
    #[arg(long)]
    pub license: bool,

    #[command(subcommand)]
    pub command: Command,
}

/// どのサブコマンドでも使えるオプション。
#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// Run as if fm was started in DIR
    #[arg(short = 'C', long, global = true, value_name = "DIR")]
    pub directory: Option<std::path::PathBuf>,

    /// Use the variant NAME (its own graph, state, history and file view)
    #[arg(long, global = true, value_name = "NAME")]
    pub variant: Option<String>,

    /// Show only errors and warnings
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Show debug messages
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// When to use colors
    #[arg(long, value_enum, default_value_t, global = true, value_name = "WHEN")]
    pub color: ColorChoice,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run targets (compiles the Flowfile first if needed)
    Run(RunArgs),
    /// Compile the Flowfile into the dependency graph
    Build,
    /// Show the state of targets
    Status {
        /// Targets to show (default: all)
        targets: Vec<String>,
    },
    /// Show the log of a job
    Log {
        /// Target whose log to show
        target: String,
        /// Show the log from this run instead of the latest one
        #[arg(long, value_name = "ID")]
        run: Option<String>,
    },
    /// Summarize the job history
    Stats {
        /// Number of recent runs to summarize
        #[arg(long, default_value_t = 20, value_name = "N")]
        runs: usize,
        /// Show every target instead of the slowest 20
        #[arg(long)]
        all: bool,
    },
    /// Add inputs and outputs that jobs used but the Flowfile does not declare
    Complete {
        /// Edit the Flowfile without asking
        #[arg(short, long)]
        yes: bool,
        /// Only show the suggestions
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Treat the current files of TARGETS as up to date without running them
    /// (after a change that does not matter, such as added whitespace)
    Accept {
        /// Targets or namespaces (globs allowed)
        #[arg(required = true)]
        targets: Vec<String>,
    },
    /// Mark TARGETS as changed so that the next run runs them (nothing runs now;
    /// for inputs that are not declared yet, or results that differ every time)
    MarkChanged {
        /// Targets or namespaces (globs allowed)
        #[arg(required = true)]
        targets: Vec<String>,
    },
    /// Print a .gitignore that leaves out what the jobs make and keeps the real inputs
    Gitignore {
        /// Write it to .gitignore instead (only the part between fm's own markers changes)
        #[arg(short, long)]
        write: bool,
    },
    /// Check the Flowfile for problems
    Lint {
        /// Fail on warnings too
        #[arg(long)]
        strict: bool,
    },
    /// Format the Flowfile and the files it sources
    Fmt {
        /// Only check; fail if a file is not formatted
        #[arg(long)]
        check: bool,
    },
    /// Open the TUI to run, watch and control jobs
    Tui {
        /// Open it inside this branch (same as `fm switch NAME -- fm tui`)
        #[arg(short, long, value_name = "NAME")]
        branch: Option<String>,
        /// Where to write the branch to open next (used by the TUI that opened this one)
        #[arg(long, hide = true)]
        next: Option<std::path::PathBuf>,
        /// Do not go back to the branch that was open last (set by `--branch main`)
        #[arg(long, hide = true)]
        stay: bool,
        /// Start with the list of branches (used by the TUI that opened this one)
        #[arg(long, hide = true)]
        list: bool,
        /// Run everything at the start, N jobs at a time (used by the TUI that opened this one)
        #[arg(long, hide = true, value_name = "N")]
        run: Option<usize>,
        /// Where to reach the GUI (used by the TUI that opened this one)
        #[arg(long, hide = true)]
        gui: Option<std::path::PathBuf>,
        /// Something to tell at the start (used when another branch had to be opened)
        #[arg(long, hide = true)]
        note: Option<String>,
    },
    /// List, create or delete branches (parts of the flow developed separately)
    Branch {
        #[command(subcommand)]
        action: Option<BranchAction>,
    },
    /// Merge requests: ask to merge a branch (inside it), or review, accept or reject one (in main)
    Merge {
        #[command(subcommand)]
        action: Option<MergeAction>,
    },
    /// Work inside a branch: start a shell (or COMMAND) where the work directory shows the branch
    Switch {
        /// Branch to enter
        name: String,
        /// Command to run instead of a shell
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Open the GUI (dependency graph and timeline)
    Gui,
    /// List the variants and their last runs
    Variants,
    /// Serve the flow to AI clients over MCP (stdio)
    Mcp,
    /// The background session (started automatically)
    #[command(name = "__session", hide = true)]
    Session,
}

#[derive(Debug, Subcommand)]
pub enum BranchAction {
    /// List the branches (the default)
    List,
    /// Make a branch for SCOPE (targets or namespaces) by copying the work directory
    Create {
        /// Branch name (a-z, 0-9, _ and -)
        name: String,
        /// Targets or namespaces the branch works on (globs allowed)
        #[arg(required = true)]
        scope: Vec<String>,
    },
    /// Copy a branch (or `main`, with all its jobs), to try something without touching it
    Copy {
        /// Branch to copy, or `main`
        from: String,
        /// Name of the copy
        name: String,
    },
    /// Give a branch another name
    Rename {
        /// Its name now
        from: String,
        /// Its new name
        to: String,
    },
    /// Delete a branch
    Delete { name: String },
}

#[derive(Debug, Subcommand)]
pub enum MergeAction {
    /// List the branches that asked for a merge (the default)
    List,
    /// Ask the main work directory to merge this branch (run inside the branch)
    Request {
        /// What the change is about
        #[arg(short, long, default_value = "")]
        message: String,
    },
    /// Show what merging a branch would change
    Show { name: String },
    /// Take the branch's changes into the main work directory (a request is not needed)
    Accept {
        name: String,
        /// Take the branch's version even where the main work directory changed too
        #[arg(long)]
        overwrite: bool,
    },
    /// Take changes into the branch you are in, from main or from another branch
    From {
        /// `main`, or the name of another branch
        source: String,
        /// Take only these jobs, namespaces or paths (default: everything that changed)
        only: Vec<String>,
        /// Where both sides changed a file, take the other side's version
        #[arg(long, conflicts_with = "keep_mine")]
        overwrite: bool,
        /// Where both sides changed a file, keep this branch's version
        #[arg(long)]
        keep_mine: bool,
        /// Only show what would change
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Decline a merge request
    Reject { name: String },
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Targets to run (default: all)
    pub targets: Vec<String>,

    /// Number of jobs to run at the same time
    #[arg(short, long, value_name = "N")]
    pub jobs: Option<usize>,

    /// Show what would run without running it
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Rerun the named targets even if they are up to date (their dependencies are
    /// checked as usual), e.g. jobs whose results depend on random numbers
    #[arg(short = 'F', long)]
    pub force: bool,

    /// Do not ask for confirmation before running
    #[arg(short, long)]
    pub yes: bool,

    /// Run jobs without the sandbox (and without tracing)
    #[arg(long)]
    pub no_sandbox: bool,

    /// Do not trace file accesses of jobs
    #[arg(long)]
    pub no_trace: bool,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::*;

    #[test]
    fn definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_run_options() {
        let cli = Cli::try_parse_from(["fm", "run", "-j", "4", "-y", "chip.cpu"]).unwrap();
        let Command::Run(run) = cli.command else {
            panic!("expected run");
        };
        assert_eq!(run.jobs, Some(4));
        assert!(run.yes && !run.dry_run);
        assert_eq!(run.targets, vec!["chip.cpu"]);
    }

    #[test]
    fn global_options_work_after_subcommand() {
        let cli = Cli::try_parse_from(["fm", "status", "-v", "--color", "never"]).unwrap();
        assert!(cli.global.verbose);
        assert_eq!(cli.global.color, ColorChoice::Never);
    }

    #[test]
    fn subcommand_is_required() {
        assert!(Cli::try_parse_from(["fm"]).is_err());
    }
}
