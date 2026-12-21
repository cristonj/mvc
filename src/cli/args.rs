use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

/// Version control for songs.
///
/// A version is what Git calls a branch, and a checkpoint is a commit. Name a
/// checkpoint by version, tag, hash or HEAD, and go back with ~ as in HEAD~2.
/// Name part of a song as TRACK/CLIP, such as "Velvet keys/Hook/notes".
#[derive(Parser)]
#[command(name = "mvc", version, max_term_width = 100, disable_help_subcommand = false)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Args)]
pub struct Global {
    /// The song: a .vibe file, its history folder or a folder with one song
    #[arg(short = 'S', long, global = true, value_name = "PATH")]
    pub song: Option<PathBuf>,
    /// Print one JSON value for programs
    #[arg(long, global = true)]
    pub json: bool,
    /// Record checkpoints as made by this AI assistant
    #[arg(long, global = true, value_name = "NAME")]
    pub agent: Option<String>,
    /// The assistant's model
    #[arg(long, global = true, value_name = "NAME")]
    pub model: Option<String>,
    /// The assistant's conversation
    #[arg(long, global = true, value_name = "ID")]
    pub thread: Option<String>,
    /// The person recording checkpoints
    #[arg(long, global = true, value_name = "NAME")]
    pub author: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Prefer {
    Ours,
    Theirs,
    /// Ours, with their clips muted on an alternates track
    Both,
}

#[derive(Args, Clone, Default)]
pub struct MergeArgs {
    /// Summary for the new checkpoint
    #[arg(short, long)]
    pub message: Option<String>,
    /// Settle conflicts without asking
    #[arg(short = 'X', long, value_name = "SIDE")]
    pub prefer: Option<Prefer>,
    /// Settle one conflict: KEY=ours, theirs, base, both, keep or a JSON value
    #[arg(long, value_name = "KEY=SIDE")]
    pub resolve: Vec<String>,
    /// Report what would happen without changing anything
    #[arg(short = 'n', long)]
    pub dry_run: bool,
    /// Record one ordinary checkpoint instead of a merge
    #[arg(long)]
    pub squash: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Start a history for a song
    Init {
        /// The .vibe file
        file: Option<PathBuf>,
        /// Summary for the first checkpoint
        #[arg(short, long, default_value = "Starting point")]
        message: String,
    },
    /// Copy a history and its song to a new file
    Clone {
        /// A song, a history folder or a bundle
        source: PathBuf,
        /// The new .vibe file
        file: PathBuf,
        /// Check out this version
        #[arg(short = 'b', long, value_name = "NAME")]
        version: Option<String>,
    },
    /// Show the version, unrecorded changes and anything unfinished
    #[command(visible_alias = "st")]
    Status,
    /// List tracks, clips and cues with their IDs
    #[command(visible_alias = "ls")]
    Outline {
        /// A checkpoint instead of the song file
        checkpoint: Option<String>,
    },
    /// Record the song as a checkpoint
    #[command(visible_alias = "ci")]
    Commit {
        /// Summary. Without one, the changes are described.
        #[arg(short, long, default_value = "")]
        message: String,
        /// Record only these parts of the song
        #[arg(long, value_name = "KEY", num_args = 1..)]
        only: Vec<String>,
        /// Replace the latest checkpoint
        #[arg(long)]
        amend: bool,
        /// Record a checkpoint even if nothing changed
        #[arg(long)]
        allow_empty: bool,
    },
    /// Compare the song file, checkpoints or versions
    Diff {
        /// Nothing for unrecorded changes, one name to compare with the file, or two. A...B compares B with their shared history.
        #[arg(num_args = 0..=2)]
        checkpoints: Vec<String>,
        /// Show only these parts of the song
        #[arg(long, value_name = "KEY", num_args = 1..)]
        only: Vec<String>,
        /// Print one line for each track instead of each change
        #[arg(long)]
        stat: bool,
        /// Exit with 1 if anything differs
        #[arg(long)]
        exit_code: bool,
    },
    /// List checkpoints, newest first
    #[command(visible_alias = "history")]
    Log {
        /// Where to start. A..B lists what B has and A does not.
        checkpoints: Vec<String>,
        #[arg(short = 'n', long, value_name = "N")]
        count: Option<usize>,
        /// Start from every version and tag
        #[arg(short, long)]
        all: bool,
        /// Draw how versions split and join
        #[arg(short, long)]
        graph: bool,
        /// Follow only the first parent of a merge
        #[arg(long)]
        first_parent: bool,
        /// Only checkpoints that changed this part of the song
        #[arg(long, value_name = "KEY", num_args = 1..)]
        only: Vec<String>,
        /// Only checkpoints whose summary contains this text
        #[arg(long, value_name = "TEXT")]
        grep: Option<String>,
        /// Only checkpoints by this person, assistant or model
        #[arg(long = "by", value_name = "NAME")]
        by: Option<String>,
        /// Only checkpoints at or after this time, such as 2026-12-21
        #[arg(long, value_name = "TIME")]
        since: Option<String>,
        /// Only checkpoints before this time
        #[arg(long, value_name = "TIME")]
        until: Option<String>,
        /// List what each checkpoint changed
        #[arg(short, long)]
        changes: bool,
        /// Print the portable MVC log, which holds no music
        #[arg(long)]
        portable: bool,
        /// Read a portable log file instead of a history
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
    },
    /// Show a checkpoint and what it changed
    Show {
        #[arg(default_value = "HEAD")]
        checkpoint: String,
        /// Print its whole song as JSON
        #[arg(long)]
        full: bool,
    },
    /// Show which checkpoint last changed each part of the song
    Blame {
        /// A part of the song, to see every value in it
        key: Option<String>,
        #[arg(long, value_name = "CHECKPOINT", default_value = "HEAD")]
        from: String,
    },
    /// List, create, delete or recover versions
    #[command(visible_alias = "versions")]
    Branch {
        /// Create this version
        name: Option<String>,
        /// Where it starts
        #[arg(default_value = "HEAD")]
        at: String,
        /// Delete versions. They can be recovered for 30 days.
        #[arg(short, long, value_name = "NAME", num_args = 1.., conflicts_with_all = ["name", "rename", "recover"])]
        delete: Vec<String>,
        /// Rename a version
        #[arg(short, long, num_args = 2, value_names = ["OLD", "NEW"], conflicts_with_all = ["name", "recover"])]
        rename: Vec<String>,
        /// Bring back a deleted version
        #[arg(long, value_name = "NAME", conflicts_with = "name")]
        recover: Option<String>,
        /// List deleted versions
        #[arg(long)]
        deleted: bool,
        /// Move an existing version, or delete one that is not merged
        #[arg(short, long)]
        force: bool,
    },
    /// Check out a version
    #[command(visible_alias = "checkout")]
    Switch {
        version: String,
        /// Create it first
        #[arg(short, long)]
        create: bool,
        /// Where a new version starts
        #[arg(long, value_name = "CHECKPOINT", default_value = "HEAD", requires = "create")]
        from: String,
        /// Bring unrecorded changes along
        #[arg(long, conflicts_with = "discard")]
        carry: bool,
        /// Drop unrecorded changes. mvc undo brings them back.
        #[arg(long)]
        discard: bool,
    },
    /// List, create or delete tags
    Tag {
        name: Option<String>,
        #[arg(default_value = "HEAD")]
        at: String,
        #[arg(short, long, value_name = "NAME", num_args = 1.., conflicts_with = "name")]
        delete: Vec<String>,
        /// Move an existing tag
        #[arg(short, long)]
        force: bool,
    },
    /// Combine other versions into this one
    #[command(visible_alias = "combine")]
    Merge {
        #[arg(required = true)]
        versions: Vec<String>,
        /// Combine into this version without checking it out
        #[arg(long, value_name = "VERSION")]
        into: Option<String>,
        #[command(flatten)]
        merge: MergeArgs,
        /// Record a merge even if this version could simply move forward
        #[arg(long, conflicts_with = "ff_only")]
        no_ff: bool,
        /// Only move forward, and fail if both versions changed
        #[arg(long)]
        ff_only: bool,
        /// Take only these parts of the song
        #[arg(long, value_name = "KEY", num_args = 1..)]
        only: Vec<String>,
    },
    /// Show the best shared checkpoints of two versions
    MergeBase { a: String, b: String },
    /// List what still needs a decision
    Conflicts,
    /// Decide conflicts
    Resolve {
        /// Conflicts to settle, by key or label
        keys: Vec<String>,
        #[arg(long, group = "side")]
        ours: bool,
        #[arg(long, group = "side")]
        theirs: bool,
        /// Go back to what both sides started from
        #[arg(long, group = "side")]
        base: bool,
        /// Keep ours, and their clip muted on an alternates track
        #[arg(long, group = "side")]
        both: bool,
        /// Leave overlapping clips where they are
        #[arg(long, group = "side")]
        keep: bool,
        /// Use this JSON value instead
        #[arg(long, group = "side", value_name = "JSON")]
        value: Option<String>,
        /// Settle every open conflict this way
        #[arg(long)]
        all: bool,
    },
    /// Go on after settling conflicts
    Continue {
        /// Take the song file as it is, as the answer to every conflict
        #[arg(long)]
        use_file: bool,
    },
    /// Give up on a merge, revert, pick or rebase
    Abort,
    /// Bring in checkpoints that another working copy added to this version
    Update {
        #[arg(short = 'X', long, value_name = "SIDE")]
        prefer: Option<Prefer>,
    },
    /// Undo what checkpoints changed, as a new checkpoint
    Revert {
        /// Checkpoints, or A..B
        #[arg(required = true)]
        checkpoints: Vec<String>,
        #[command(flatten)]
        replay: ReplayArgs,
    },
    /// Copy the changes of checkpoints from another version
    #[command(visible_alias = "pick")]
    CherryPick {
        /// Checkpoints, or A..B
        #[arg(required = true)]
        checkpoints: Vec<String>,
        #[command(flatten)]
        replay: ReplayArgs,
    },
    /// Replay this version's checkpoints on top of another
    Rebase {
        onto: String,
        #[arg(short = 'X', long, value_name = "SIDE")]
        prefer: Option<Prefer>,
    },
    /// Put the song file, or parts of it, back to a checkpoint
    Restore {
        keys: Vec<String>,
        #[arg(long, value_name = "CHECKPOINT", default_value = "HEAD")]
        from: String,
    },
    /// Move this version to another checkpoint
    Reset {
        checkpoint: String,
        /// Leave the song file as it is
        #[arg(long)]
        soft: bool,
    },
    /// Put unrecorded changes aside
    Stash {
        #[command(subcommand)]
        action: Option<StashAction>,
    },
    /// Reverse the last command that changed this song
    Undo {
        /// An earlier entry from mvc journal
        id: Option<String>,
    },
    /// Repeat what was undone
    Redo { id: Option<String> },
    /// List every change made with mvc
    #[command(visible_alias = "reflog")]
    Journal {
        #[arg(short = 'n', long, value_name = "N", default_value_t = 20)]
        count: usize,
    },
    /// Find the checkpoint where something went wrong
    Bisect {
        #[command(subcommand)]
        action: BisectAction,
    },
    /// Give each person or agent their own copy of the song
    Work {
        #[command(subcommand)]
        action: WorkAction,
    },
    /// Propose, review and combine versions
    #[command(visible_alias = "request")]
    Pr {
        #[command(subcommand)]
        action: PrAction,
    },
    /// Print a part of the song as JSON
    Get {
        key: Option<String>,
        #[arg(long, value_name = "CHECKPOINT")]
        from: Option<String>,
    },
    /// Change a value in the song file
    Set {
        /// Such as "Velvet keys/volume_db" or bpm
        key: String,
        /// JSON, or plain text
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Add tracks, clips, notes, automation, cues or recordings
    Add {
        #[command(subcommand)]
        what: AddWhat,
    },
    /// Remove parts of the song file
    Rm {
        #[arg(required = true)]
        keys: Vec<String>,
    },
    /// Move a clip to another place or track, or a track to another position
    Mv {
        key: String,
        /// Track to move a clip to
        #[arg(long, value_name = "TRACK")]
        to: Option<String>,
        /// Beat for a clip
        #[arg(long, value_name = "BEAT")]
        start: Option<f64>,
        /// Position for a track, counted from 1
        #[arg(long, value_name = "N", conflicts_with_all = ["to", "start"])]
        position: Option<usize>,
    },
    /// Write a checkpoint to a new .vibe, .mid or .json file
    Export {
        file: PathBuf,
        #[arg(long, value_name = "CHECKPOINT")]
        from: Option<String>,
        /// Replace an existing file
        #[arg(short, long)]
        force: bool,
    },
    /// Manage other histories to share with
    Remote {
        #[command(subcommand)]
        action: Option<RemoteAction>,
    },
    /// Copy new checkpoints from a remote
    Fetch {
        #[arg(default_value = "origin")]
        remote: String,
    },
    /// Fetch, then combine the remote's version into this one
    Pull {
        #[arg(default_value = "origin")]
        remote: String,
        #[command(flatten)]
        merge: MergeArgs,
        #[arg(long)]
        ff_only: bool,
    },
    /// Copy versions to a remote
    Push {
        #[arg(default_value = "origin")]
        remote: String,
        /// Versions or tags. The current version without any.
        names: Vec<String>,
        /// Also push every tag
        #[arg(long)]
        tags: bool,
        /// Replace checkpoints that the remote has and you do not
        #[arg(short, long)]
        force: bool,
    },
    /// Pack versions into one file, or read one
    Bundle {
        #[command(subcommand)]
        action: BundleAction,
    },
    /// Validate a history or a log
    #[command(visible_alias = "verify")]
    Check { path: Option<PathBuf> },
    /// Remove content that nothing uses
    Gc {
        /// Keep unused content for this long
        #[arg(long, default_value_t = 30)]
        days: u64,
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// Read or change settings
    ///
    /// author.name is recorded with your checkpoints. require_approvals is the
    /// number of approvals a request needs.
    Config {
        key: Option<String>,
        value: Option<String>,
        #[arg(long, requires = "key")]
        unset: bool,
    },
    /// Run many commands from standard input in one process
    ///
    /// Each line is a command without "mvc", as words or as a JSON array.
    Batch {
        /// Go on after an error
        #[arg(short, long)]
        keep_going: bool,
    },
    /// Back songs up to Git and GitHub. See mvc git --help.
    Git,
    /// Print a completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the version of mvc and of the formats
    Version,
}

#[derive(Args)]
pub struct ReplayArgs {
    /// Take only these parts of the song
    #[arg(long, value_name = "KEY", num_args = 1..)]
    pub only: Vec<String>,
    #[arg(short, long)]
    pub message: Option<String>,
    #[arg(short = 'X', long, value_name = "SIDE")]
    pub prefer: Option<Prefer>,
    /// For a merge, the parent to compare with, counted from 1
    #[arg(short = 'P', long, value_name = "N", default_value_t = 1)]
    pub mainline: usize,
    /// Change the song file without recording a checkpoint
    #[arg(short = 'n', long)]
    pub no_commit: bool,
}

#[derive(Subcommand)]
pub enum StashAction {
    /// Put changes aside
    Push {
        #[arg(short, long, default_value = "")]
        message: String,
        #[arg(long, value_name = "KEY", num_args = 1..)]
        only: Vec<String>,
    },
    List,
    Show {
        name: Option<String>,
    },
    /// Bring changes back and forget the stash
    Pop {
        name: Option<String>,
        #[arg(short = 'X', long, value_name = "SIDE")]
        prefer: Option<Prefer>,
    },
    /// Bring changes back and keep the stash
    Apply {
        name: Option<String>,
        #[arg(short = 'X', long, value_name = "SIDE")]
        prefer: Option<Prefer>,
    },
    Drop {
        name: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum BisectAction {
    /// Name a checkpoint that sounds wrong and older ones that sound right
    Start {
        bad: String,
        #[arg(required = true)]
        good: Vec<String>,
    },
    Good {
        checkpoint: Option<String>,
    },
    Bad {
        checkpoint: Option<String>,
    },
    /// Leave out a checkpoint that cannot be judged
    Skip {
        checkpoint: Option<String>,
    },
    /// Judge every step with a command. Exit code 0 is good and 125 skips.
    Run {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Stop and put the song back
    Reset,
}

#[derive(Subcommand)]
pub enum WorkAction {
    /// Make a working copy with its own version
    Add {
        name: String,
        /// The new .vibe file. By default Song.NAME.vibe beside the song.
        file: Option<PathBuf>,
        /// Version to check out. By default a new one called NAME.
        #[arg(short = 'b', long = "branch", visible_alias = "version", value_name = "VERSION")]
        branch: Option<String>,
        /// Where a new version starts
        #[arg(long, value_name = "CHECKPOINT", default_value = "HEAD")]
        from: String,
    },
    List,
    /// Delete a working copy. Its version stays.
    Remove {
        name: String,
        /// Also delete its version if that is merged
        #[arg(long)]
        delete_branch: bool,
        /// Drop unrecorded changes
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Subcommand)]
pub enum PrAction {
    /// Ask to combine a version into another
    Create {
        #[arg(short, long, default_value = "")]
        title: String,
        #[arg(short, long, default_value = "")]
        body: String,
        /// The version to combine. By default the current one.
        #[arg(long, value_name = "VERSION")]
        from: Option<String>,
        #[arg(long, value_name = "VERSION", default_value = "Main")]
        into: String,
    },
    List {
        #[arg(long, default_value = "open", value_parser = ["open", "closed", "merged", "all"])]
        state: String,
    },
    /// Show a request with its discussion and conflicts
    #[command(visible_alias = "view")]
    Show {
        number: u64,
    },
    /// Show what a request would change
    Diff {
        number: u64,
    },
    /// Check out the version of a request
    Checkout {
        number: u64,
    },
    Comment {
        number: u64,
        #[arg(short, long)]
        body: String,
        /// The part of the song this is about
        #[arg(long, value_name = "KEY")]
        on: Option<String>,
    },
    Review {
        number: u64,
        #[arg(long, group = "verdict")]
        approve: bool,
        #[arg(long, group = "verdict")]
        request_changes: bool,
        #[arg(short, long, default_value = "")]
        body: String,
    },
    Edit {
        number: u64,
        #[arg(short, long)]
        title: Option<String>,
        #[arg(short, long)]
        body: Option<String>,
        #[arg(long, value_name = "VERSION")]
        into: Option<String>,
    },
    /// Combine a request into its target
    Merge {
        number: u64,
        #[command(flatten)]
        merge: MergeArgs,
        /// Delete the version afterwards
        #[arg(short, long)]
        delete_branch: bool,
        /// Ignore missing approvals and requested changes
        #[arg(short, long)]
        force: bool,
    },
    Close {
        number: u64,
    },
    Reopen {
        number: u64,
    },
}

#[derive(Subcommand)]
pub enum AddWhat {
    Track {
        name: String,
        #[arg(long, default_value = "keys",
            value_parser = ["keys", "bass", "pad", "pluck", "lead", "bell", "drums", "audio"])]
        sound: String,
        /// Make it a bus that other tracks can feed
        #[arg(long)]
        bus: bool,
    },
    Clip {
        track: String,
        #[arg(long, default_value = "")]
        name: String,
        #[arg(long, value_name = "BEAT", default_value_t = 0.)]
        start: f64,
        /// In beats. By default it fits the notes, in whole bars of four.
        #[arg(long, value_name = "BEATS")]
        length: Option<f64>,
        /// "PITCH START LENGTH [VELOCITY]" for each note, from the clip's start
        #[arg(long, value_name = "NOTE", num_args = 1..)]
        notes: Vec<String>,
    },
    /// Add notes to a clip, such as "C4 0 1 0.8"
    Note {
        clip: String,
        #[arg(required = true)]
        notes: Vec<String>,
    },
    /// Add an automation point
    Point {
        track: String,
        /// Such as volume, pan or cutoff
        target: String,
        beat: f64,
        #[arg(allow_hyphen_values = true)]
        value: f64,
        #[arg(long, value_parser = ["linear", "hold", "ease_in", "ease_out", "smooth"])]
        curve: Option<String>,
    },
    /// Add a section marker
    Marker { text: String, beat: f64 },
    /// Add a lyric line
    Lyric { text: String, beat: f64 },
    /// Add a recording
    Audio {
        file: PathBuf,
        /// An audio track. By default a new one.
        #[arg(long)]
        track: Option<String>,
        #[arg(long, value_name = "BEAT", default_value_t = 0.)]
        start: f64,
        /// In beats. Read from WAV files by default.
        #[arg(long, value_name = "BEATS")]
        length: Option<f64>,
    },
}

#[derive(Subcommand)]
pub enum RemoteAction {
    List,
    /// Add another song or history folder, such as one on a shared drive
    Add {
        name: String,
        path: String,
    },
    Remove {
        name: String,
    },
}

#[derive(Subcommand)]
pub enum BundleAction {
    /// Write versions and tags to a file. Everything without names.
    Create { file: PathBuf, names: Vec<String> },
    /// Bring a bundle's versions in as NAME/VERSION
    Import {
        file: PathBuf,
        #[arg(long = "as", value_name = "NAME", default_value = "bundle")]
        name: String,
    },
}
