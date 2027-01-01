#![windows_subsystem = "windows"]

mod advanced;
mod aliases;
mod calculator;
mod catalog;
mod chat;
mod client;
mod downloads;
mod executor;
mod mail;
mod meeting;
mod memory;
mod messages;
mod natural;
mod navigation;
mod plan;
mod planning;
mod pointer;
mod profile;
mod provider;
mod questions;
mod reply;
mod screen;
mod session;
mod settings_ui;
mod synth;
mod transcript;
mod ui;
mod veya;
mod visual;
mod voice;
mod workflow;

#[derive(Clone)]
pub struct Prefs {
    pub type_shortcut: String,
    pub voice_shortcut: String,
    pub follow: bool,
    pub anonymous: bool,
    pub voice_toggle: bool,
    pub context: bool,
    pub desktop_mail: bool,
    pub review_voice: bool,
    pub auto_ask: bool,
    pub auto_draft: bool,
    pub recent_chat: bool,
    pub provider_name: String,
    profile_key: String,
    pub spoken: bool,
    pub share_window: bool,
}

pub(crate) enum Request {
    Submit {
        text: String,
        origin: isize,
        pid: u32,
    },
    ReviewedVoice {
        text: String,
        origin: isize,
        pid: u32,
        language: Option<synth::Language>,
    },
    Settings,
    Setup,
    Status,
    Voice {
        origin: isize,
        pid: u32,
        hold: bool,
    },
    StopVoice,
    StopReply,
    Approve {
        origin: isize,
        pid: u32,
    },
    Cancel,
    Quit,
}
pub(crate) enum Reply {
    Status(String),
    Done(String),
    Hide,
    Suspend(std::sync::mpsc::Sender<()>),
    Microphone(voice::Progress),
    VoiceAnswer(String),
    Resume(Prefs),
    Suggest(String),
    VoiceReview(String, Option<synth::Language>, (isize, u32)),
    ReviewNavigation(String, std::time::Instant),
}

fn main() -> std::process::ExitCode {
    session::start()
}
