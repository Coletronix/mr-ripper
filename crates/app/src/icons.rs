//! Phosphor icons (MIT), by code point.
macro_rules! icons { ($($name:ident = $code:literal;)*) => { $(pub const $name: &str = $code;)* } }
icons! {
    DISC = "\u{e564}";
    VINYL = "\u{ecac}";
    SPEAKER = "\u{e44a}";
    SUBTITLES = "\u{e1a8}";
    EJECT = "\u{e212}";
    FOLDER_OPEN = "\u{e256}";
    X = "\u{e4f6}";
    CHECK = "\u{e182}";
    CHECK_CIRCLE = "\u{e184}";
    WARNING = "\u{e4e0}";
    WARNING_CIRCLE = "\u{e4e2}";
    INFO = "\u{e2ce}";
    GEAR = "\u{e272}";
    REFRESH = "\u{e094}";
    PLUS = "\u{e3d4}";
    MINUS = "\u{e32a}";
    SQUARE = "\u{e45e}";
    CARET_DOWN = "\u{e136}";
    CARET_RIGHT = "\u{e13a}";
    DOWNLOAD = "\u{e20c}";
    DRIVE = "\u{e29e}";
    LOCK = "\u{e2fa}";
    LIST_CHECKS = "\u{eadc}";
    STAR = "\u{e46a}";
    TERMINAL = "\u{eae8}";
    STACK = "\u{e466}";
    ARCHIVE = "\u{e00c}";
    HOURGLASS = "\u{e2b8}";
    SEAL = "\u{e606}";
    UNDO = "\u{e038}";
    KEY = "\u{e2d6}";
    BROWSE = "\u{e5de}";
    COPY = "\u{e1ca}";
    MORE = "\u{e1fe}";
    PUZZLE = "\u{e596}";
    EYE = "\u{e220}";
    EYE_SLASH = "\u{e224}";
    PAPER_PLANE = "\u{e398}";
    TRASH = "\u{e4a6}";
}

/// The icons a plugin can choose from, by Phosphor's names.
pub fn named(name: &str) -> &'static str {
    match name {
        "device-mobile" => "\u{e1e0}",
        "discord-logo" => "\u{e61a}",
        "slack-logo" => "\u{e5a8}",
        "telegram-logo" => "\u{e5bc}",
        "globe-simple" => "\u{e28e}",
        "terminal-window" => TERMINAL,
        "envelope" => "\u{e214}",
        "bell" => "\u{e0ce}",
        "chat-circle" => "\u{e168}",
        "megaphone" => "\u{e324}",
        "house" => "\u{e2c2}",
        "folder" => "\u{e24a}",
        "lightning" => "\u{e2de}",
        _ => PUZZLE,
    }
}
