use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "SoundFlow",
    version,
    about = "Low-latency microphone monitoring",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Write diagnostic logs (maximum 1 MiB)
    #[arg(long)]
    pub log: bool,
    /// Start hidden in the notification area
    #[arg(long)]
    pub tray: bool,
    /// List selectable capture and playback devices
    #[arg(long)]
    pub list_devices: bool,
    /// Print the current default playback tooltip without opening the app
    #[arg(long)]
    pub tray_status: bool,
    /// Verify monitor output selections by endpoint ID without starting audio
    #[arg(long)]
    pub monitor_output_report: bool,
    /// Compare audio scheduling modes with a muted output (does not record audio)
    #[arg(long)]
    pub latency_probe: bool,
    /// List Windows playback endpoints and their current default
    #[arg(long)]
    pub system_output_list: bool,
    /// Verify the Windows playback API without changing the active endpoints
    #[arg(long)]
    pub verify_system_output: bool,
    /// Open the Windows playback picker (including in the running instance)
    #[arg(long)]
    pub output_menu: bool,
    /// Open the same menu as right-clicking the tray icon
    #[arg(long)]
    pub monitor_menu: bool,
    /// Open preferences in the running instance
    #[arg(long)]
    pub settings: bool,
    /// Gracefully stop an existing instance (for updates and uninstall)
    #[arg(long)]
    pub quit: bool,
    /// Read real Windows playback and audio-session volumes without changing them
    #[arg(long)]
    pub mixer_report: bool,
    /// Verify read access to the Windows mixer
    #[arg(long)]
    pub verify_mixer: bool,

    /// Run a twelve-second muted audio and delay-preset check
    #[arg(long)]
    pub smoke_test: bool,

    /// Run a twenty-five-second muted device and dropout recovery check
    #[arg(long)]
    pub reconnect_test: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run SoundFlow at login (--remove to undo)
    Startup {
        /// Remove the startup entry instead of adding it
        #[arg(long)]
        remove: bool,
    },
}
