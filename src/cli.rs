use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "tgd",
    version,
    about = "tgd — simple, robust terminal wrapper around tdl CLI."
)]
pub struct Cli {
    /// Direct Telegram message link or channel username/link to download.
    #[arg(value_name = "LINK")]
    pub link: Option<String>,

    /// Run system diagnostics and verify tdl installation, cache, and paths.
    #[arg(long)]
    pub doctor: bool,

    /// Simulate downloads and display the generated tdl command without running it.
    #[arg(long = "dry-run")]
    pub dry_run: bool,

    /// Channel ID, username, or name for direct CLI download.
    #[arg(short = 'c', long)]
    pub channel: Option<String>,

    /// Number of latest files to download in direct CLI mode.
    #[arg(long)]
    pub latest: Option<u64>,

    /// Filter file type: All, Video, Audio, PDF-Docs, Images, Archives.
    #[arg(long = "type", default_value = "All")]
    pub file_type: String,

    /// Custom destination directory for download.
    #[arg(long = "dir")]
    pub dest_dir: Option<PathBuf>,

    /// Telegram account namespace (default: auto-detected or active).
    #[arg(short = 'n', long = "ns")]
    pub namespace: Option<String>,

    /// Use a Telegram takeout session for downloads (helps bypass CDN DC redirects).
    #[arg(long)]
    pub takeout: bool,
}
