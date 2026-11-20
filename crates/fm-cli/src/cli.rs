//! コマンドライン引数の定義。
//!
//! サブコマンドは fm が定義する固定のもので、ターゲット名をサブコマンドとしては扱わない。

use clap::{Args, Parser, Subcommand};

use crate::output::ColorChoice;

#[derive(Debug, Parser)]
#[command(name = "fm", version, about = "Flow manager", propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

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
    Tui,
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

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Targets to run (default: all)
    pub targets: Vec<String>,

    /// Number of jobs to run at the same time
    #[arg(short, long, value_name = "N")]
    pub jobs: Option<usize>,

    /// Keep going when a job fails
    #[arg(short, long)]
    pub keep_going: bool,

    /// Show what would run without running it
    #[arg(short = 'n', long)]
    pub dry_run: bool,

    /// Run every target even if it is up to date
    #[arg(short = 'B', long)]
    pub always: bool,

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
        let cli = Cli::try_parse_from(["fm", "run", "-j", "4", "-k", "-y", "chip.cpu"]).unwrap();
        let Command::Run(run) = cli.command else {
            panic!("expected run");
        };
        assert_eq!(run.jobs, Some(4));
        assert!(run.keep_going && run.yes && !run.dry_run);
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
