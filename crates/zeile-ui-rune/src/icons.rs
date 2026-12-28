//! Crisp Lucide-style line icons drawn as inline SVG, looked up by the kebab-case names
//! plugins send in `UiNode::icon` and the chrome uses for its own buttons.
//!
//! Every icon is a 24-point grid of round-capped strokes in `currentColor`, so one
//! `.color(...)` tints it. Unknown names draw nothing: a plugin can never smuggle a path or
//! an arbitrary SVG through an icon name.

use rune::{Color, El, Icon, el, icon};
use zeile_core::LanguageId;

use crate::theme::Theme;

/// Declares a static Lucide-style icon: a 24-unit view of round-capped strokes.
macro_rules! lucide {
    ($ident:ident, $name:literal, $body:literal) => {
        static $ident: Icon = Icon {
            name: concat!("zeile-", $name),
            view: 24.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round">"#,
                $body,
                "</g>"
            ),
        };
    };
}

lucide!(
    FOLDER,
    "folder",
    r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#
);
lucide!(
    FOLDER_OPEN,
    "folder-open",
    r#"<path d="m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2"/>"#
);
lucide!(
    FILE,
    "file",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>"#
);
lucide!(
    FILE_CODE,
    "file-code",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 13-2 2 2 2"/><path d="m14 17 2-2-2-2"/>"#
);
lucide!(
    FILE_RUST,
    "file-rust",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M9.5 18.5v-6h2.75a1.75 1.75 0 0 1 0 3.5H9.5"/><path d="m12.25 16 2.25 2.5"/>"#
);
lucide!(
    FILE_MD,
    "file-md",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M7.5 18v-5l2 2.5 2-2.5v5"/><path d="M15.5 13v5"/><path d="m14 16.5 1.5 1.5 1.5-1.5"/>"#
);
lucide!(
    FILE_ORG,
    "file-org",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 13h.01"/><path d="M11 13h5"/><path d="M8 17h.01"/><path d="M11 17h5"/>"#
);
lucide!(
    FILE_TOML,
    "file-toml",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M9 13h6"/><path d="M12 13v6"/>"#
);
lucide!(
    FILE_JSON,
    "file-json",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 12a1 1 0 0 0-1 1v1a1 1 0 0 1-1 1 1 1 0 0 1 1 1v1a1 1 0 0 0 1 1"/><path d="M14 18a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1 1 1 0 0 1-1-1v-1a1 1 0 0 0-1-1"/>"#
);
lucide!(
    FILE_PLUS,
    "file-plus",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M9 15h6"/><path d="M12 18v-6"/>"#
);
lucide!(
    FUNCTION,
    "function",
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 17c2 0 2.8-1 2.8-2.8V10c0-2 1-3.3 3.2-3"/><path d="M9 11.2h5.7"/>"#
);
lucide!(
    STRUCT,
    "struct",
    r#"<path d="M8 3H7a2 2 0 0 0-2 2v5a2 2 0 0 1-2 2 2 2 0 0 1 2 2v5c0 1.1.9 2 2 2h1"/><path d="M16 21h1a2 2 0 0 0 2-2v-5c0-1.1.9-2 2-2a2 2 0 0 1-2-2V5a2 2 0 0 0-2-2h-1"/>"#
);
lucide!(
    ENUM,
    "enum",
    r#"<rect x="3" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><path d="M14 4h7"/><path d="M14 9h7"/><path d="M14 15h7"/><path d="M14 20h7"/>"#
);
lucide!(
    TRAIT,
    "trait",
    r#"<path d="M5.5 8.5 9 12l-3.5 3.5L2 12l3.5-3.5Z"/><path d="m12 2 3.5 3.5L12 9 8.5 5.5 12 2Z"/><path d="M18.5 8.5 22 12l-3.5 3.5L15 12l3.5-3.5Z"/><path d="m12 15 3.5 3.5L12 22l-3.5-3.5L12 15Z"/>"#
);
lucide!(
    IMPL,
    "impl",
    r#"<path d="m16 18 6-6-6-6"/><path d="m8 6-6 6 6 6"/>"#
);
lucide!(
    MODULE,
    "module",
    r#"<path d="m7.5 4.27 9 5.15"/><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5"/><path d="M12 22V12"/>"#
);
lucide!(
    CONSTANT,
    "constant",
    r#"<path d="M2.7 10.3a2.41 2.41 0 0 0 0 3.41l7.59 7.59a2.41 2.41 0 0 0 3.41 0l7.59-7.59a2.41 2.41 0 0 0 0-3.41L13.7 2.71a2.41 2.41 0 0 0-3.41 0Z"/>"#
);
lucide!(
    TYPE,
    "type",
    r#"<path d="M4 7V4h16v3"/><path d="M9 20h6"/><path d="M12 4v16"/>"#
);
lucide!(
    HEADING,
    "heading",
    r#"<path d="M6 12h12"/><path d="M6 20V4"/><path d="M18 20V4"/>"#
);
lucide!(
    SYMBOL,
    "symbol",
    r#"<circle cx="12" cy="12" r="4"/><path d="M16 8v5a3 3 0 0 0 6 0v-1a10 10 0 1 0-4 8"/>"#
);
lucide!(
    LIST_TREE,
    "list-tree",
    r#"<path d="M21 12h-8"/><path d="M21 6H8"/><path d="M21 18h-8"/><path d="M3 6v4c0 1.1.9 2 2 2h3"/><path d="M3 10v6c0 1.1.9 2 2 2h3"/>"#
);
lucide!(CHECK, "check", r#"<path d="M20 6 9 17l-5-5"/>"#);
lucide!(CIRCLE, "circle", r#"<circle cx="12" cy="12" r="9"/>"#);
lucide!(
    CIRCLE_DOT,
    "circle-dot",
    r#"<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="2.5" fill="currentColor" stroke="none"/>"#
);
lucide!(
    CIRCLE_CHECK,
    "circle-check",
    r#"<circle cx="12" cy="12" r="10"/><path d="m9 12 2 2 4-4"/>"#
);
lucide!(
    CIRCLE_X,
    "circle-x",
    r#"<circle cx="12" cy="12" r="10"/><path d="m15 9-6 6"/><path d="m9 9 6 6"/>"#
);
lucide!(
    CLOCK,
    "clock",
    r#"<circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/>"#
);
lucide!(X, "x", r#"<path d="M18 6 6 18"/><path d="m6 6 12 12"/>"#);
lucide!(
    ALERT,
    "alert",
    r#"<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/>"#
);
lucide!(
    INFO,
    "info",
    r#"<circle cx="12" cy="12" r="10"/><path d="M12 16v-4"/><path d="M12 8h.01"/>"#
);
lucide!(
    CALENDAR,
    "calendar",
    r#"<path d="M8 2v4"/><path d="M16 2v4"/><rect width="18" height="18" x="3" y="4" rx="2"/><path d="M3 10h18"/>"#
);
lucide!(
    TAG,
    "tag",
    r#"<path d="M12.586 2.586A2 2 0 0 0 11.172 2H4a2 2 0 0 0-2 2v7.172a2 2 0 0 0 .586 1.414l8.704 8.704a2.426 2.426 0 0 0 3.42 0l6.58-6.58a2.426 2.426 0 0 0 0-3.42z"/><circle cx="7.5" cy="7.5" r="1" fill="currentColor" stroke="none"/>"#
);
lucide!(
    UNLINK,
    "unlink",
    r#"<path d="m18.84 12.25 1.72-1.71h-.02a5.004 5.004 0 0 0-.12-7.07 5.006 5.006 0 0 0-6.95 0l-1.72 1.71"/><path d="m5.17 11.75-1.71 1.71a5.004 5.004 0 0 0 .12 7.07 5.006 5.006 0 0 0 6.95 0l1.71-1.71"/><path d="M8 2v3"/><path d="M2 8h3"/><path d="M16 19v3"/><path d="M19 16h3"/>"#
);
lucide!(
    ARROW_DOWN_LEFT,
    "arrow-down-left",
    r#"<path d="M17 7 7 17"/><path d="M17 17H7V7"/>"#
);
lucide!(
    ARROW_UP_RIGHT,
    "arrow-up-right",
    r#"<path d="M7 7h10v10"/><path d="M7 17 17 7"/>"#
);
lucide!(
    PENCIL,
    "pencil",
    r#"<path d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"/><path d="m15 5 4 4"/>"#
);
lucide!(
    BOT,
    "bot",
    r#"<path d="M12 8V4H8"/><rect width="16" height="12" x="4" y="8" rx="2"/><path d="M2 14h2"/><path d="M20 14h2"/><path d="M15 13v2"/><path d="M9 13v2"/>"#
);
lucide!(
    TERMINAL,
    "terminal",
    r#"<path d="m4 17 6-6-6-6"/><path d="M12 19h8"/>"#
);
lucide!(
    SEARCH,
    "search",
    r#"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>"#
);
lucide!(
    GIT_BRANCH,
    "git-branch",
    r#"<path d="M6 3v12"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/>"#
);
lucide!(
    SPLIT,
    "split",
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/>"#
);
lucide!(
    MAXIMIZE,
    "maximize",
    r#"<path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/>"#
);
lucide!(
    ZEN,
    "zen",
    r#"<circle cx="12" cy="12" r="3"/><path d="M3 7V5a2 2 0 0 1 2-2h2"/><path d="M17 3h2a2 2 0 0 1 2 2v2"/><path d="M21 17v2a2 2 0 0 1-2 2h-2"/><path d="M7 21H5a2 2 0 0 1-2-2v-2"/>"#
);
lucide!(
    SLIDERS,
    "sliders",
    r#"<path d="M21 4h-7"/><path d="M10 4H3"/><path d="M21 12h-9"/><path d="M8 12H3"/><path d="M21 20h-5"/><path d="M12 20H3"/><path d="M14 2v4"/><path d="M8 10v4"/><path d="M16 18v4"/>"#
);
lucide!(
    SPARKLES,
    "sparkles",
    r#"<path d="M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z"/><path d="M20 3v4"/><path d="M22 5h-4"/>"#
);
lucide!(
    BELL,
    "bell",
    r#"<path d="M10.268 21a2 2 0 0 0 3.464 0"/><path d="M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"/>"#
);
lucide!(
    CHEVRON_RIGHT,
    "chevron-right",
    r#"<path d="m9 18 6-6-6-6"/>"#
);
lucide!(CHEVRON_DOWN, "chevron-down", r#"<path d="m6 9 6 6 6-6"/>"#);
lucide!(
    PANEL_RIGHT,
    "panel-right",
    r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/>"#
);
lucide!(
    LAYERS,
    "layers",
    r#"<path d="M12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83z"/><path d="M2 12a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 12"/><path d="M2 17a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 17"/>"#
);
lucide!(
    BOOK_OPEN,
    "book-open",
    r#"<path d="M12 7v14"/><path d="M3 18a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h5a4 4 0 0 1 4 4 4 4 0 0 1 4-4h5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1h-6a3 3 0 0 0-3 3 3 3 0 0 0-3-3z"/>"#
);
lucide!(
    NETWORK,
    "network",
    r#"<rect x="16" y="16" width="6" height="6" rx="1"/><rect x="2" y="16" width="6" height="6" rx="1"/><rect x="9" y="2" width="6" height="6" rx="1"/><path d="M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3"/><path d="M12 12V8"/>"#
);
lucide!(PLUS, "plus", r#"<path d="M5 12h14"/><path d="M12 5v14"/>"#);
lucide!(
    KEYBOARD,
    "keyboard",
    r#"<path d="M10 8h.01"/><path d="M12 12h.01"/><path d="M14 8h.01"/><path d="M16 12h.01"/><path d="M18 8h.01"/><path d="M6 8h.01"/><path d="M7 16h10"/><path d="M8 12h.01"/><rect width="20" height="16" x="2" y="4" rx="2"/>"#
);
lucide!(
    PALETTE,
    "palette",
    r#"<circle cx="13.5" cy="6.5" r="1" fill="currentColor" stroke="none"/><circle cx="17.5" cy="10.5" r="1" fill="currentColor" stroke="none"/><circle cx="8.5" cy="7.5" r="1" fill="currentColor" stroke="none"/><circle cx="6.5" cy="12.5" r="1" fill="currentColor" stroke="none"/><path d="M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z"/>"#
);
lucide!(
    ROTATE_CCW,
    "rotate-ccw",
    r#"<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/>"#
);
lucide!(
    DOWNLOAD,
    "download",
    r#"<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m7 10 5 5 5-5"/><path d="M12 15V3"/>"#
);
lucide!(
    PAUSE,
    "pause",
    r#"<rect x="14" y="4" width="4" height="16" rx="1"/><rect x="6" y="4" width="4" height="16" rx="1"/>"#
);
lucide!(
    HISTORY,
    "history",
    r#"<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/>"#
);
lucide!(
    COMPASS,
    "compass",
    r#"<path d="m16.24 7.76-1.804 5.411a2 2 0 0 1-1.265 1.265L7.76 16.24l1.804-5.411a2 2 0 0 1 1.265-1.265z"/><circle cx="12" cy="12" r="10"/>"#
);
lucide!(
    ZOOM_IN,
    "zoom-in",
    r#"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.35-4.35"/><path d="M11 8v6"/><path d="M8 11h6"/>"#
);
lucide!(
    ZOOM_OUT,
    "zoom-out",
    r#"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.35-4.35"/><path d="M8 11h6"/>"#
);
lucide!(
    DOT,
    "dot",
    r#"<circle cx="12" cy="12" r="4.5" fill="currentColor" stroke="none"/>"#
);

lucide!(
    UPLOAD,
    "upload",
    r#"<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m17 8-5-5-5 5"/><path d="M12 3v12"/>"#
);
lucide!(MINUS, "minus", r#"<path d="M5 12h14"/>"#);
lucide!(
    GIT_COMMIT,
    "git-commit",
    r#"<circle cx="12" cy="12" r="3"/><path d="M3 12h6"/><path d="M15 12h6"/>"#
);
lucide!(
    ARCHIVE,
    "archive",
    r#"<rect width="20" height="5" x="2" y="3" rx="1"/><path d="M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8"/><path d="M10 12h4"/>"#
);
lucide!(
    CIRCLE_HELP,
    "circle-help",
    r#"<circle cx="12" cy="12" r="10"/><path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"/><path d="M12 17h.01"/>"#
);
lucide!(
    REFRESH,
    "refresh-cw",
    r#"<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/>"#
);
lucide!(
    UNDO,
    "undo",
    r#"<path d="M9 14 4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11"/>"#
);
lucide!(
    TRASH,
    "trash",
    r#"<path d="M3 6h18"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6"/><path d="M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>"#
);
lucide!(
    CODE,
    "code",
    r#"<path d="m16 18 6-6-6-6"/><path d="m8 6-6 6 6 6"/>"#
);
lucide!(
    GIT_PULL_REQUEST,
    "git-pull-request",
    r#"<circle cx="18" cy="18" r="3"/><circle cx="6" cy="6" r="3"/><path d="M13 6h3a2 2 0 0 1 2 2v7"/><path d="M6 9v12"/>"#
);
lucide!(
    GIT_MERGE,
    "git-merge",
    r#"<circle cx="18" cy="18" r="3"/><circle cx="6" cy="6" r="3"/><path d="M6 21V9a9 9 0 0 0 9 9"/>"#
);
lucide!(
    MESSAGE_SQUARE,
    "message-square",
    r#"<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>"#
);
lucide!(
    TYPE_FACE,
    "typeface",
    r#"<path d="M4 7V4h16v3"/><path d="M9 20h6"/><path d="M12 4v16"/>"#
);

lucide!(
    EXTERNAL_LINK,
    "external-link",
    r#"<path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"#
);
lucide!(
    BAR_CHART,
    "bar-chart",
    r#"<path d="M3 3v16a2 2 0 0 0 2 2h16"/><path d="M18 17V9"/><path d="M13 17V5"/><path d="M8 17v-3"/>"#
);
lucide!(
    TABLE,
    "table",
    r#"<path d="M12 3v18"/><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 9h18"/><path d="M3 15h18"/>"#
);
lucide!(
    FILE_TEXT,
    "file-text",
    r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/>"#
);
lucide!(
    INBOX,
    "inbox",
    r#"<path d="M22 12h-6l-2 3h-4l-2-3H2"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/>"#
);
lucide!(
    TEXT,
    "text",
    r#"<path d="M17 6H3"/><path d="M21 12H3"/><path d="M15 18H3"/>"#
);
lucide!(
    LIST,
    "list",
    r#"<path d="M3 6h.01"/><path d="M3 12h.01"/><path d="M3 18h.01"/><path d="M8 6h13"/><path d="M8 12h13"/><path d="M8 18h13"/>"#
);
lucide!(
    LIST_CHECKS,
    "list-checks",
    r#"<path d="m3 17 2 2 4-4"/><path d="m3 7 2 2 4-4"/><path d="M13 6h8"/><path d="M13 12h8"/><path d="M13 18h8"/>"#
);
lucide!(
    TIMER,
    "timer",
    r#"<path d="M10 2h4"/><path d="m12 14 3-3"/><circle cx="12" cy="14" r="8"/>"#
);
lucide!(PLAY, "play", r#"<path d="M6 3v18l14-9Z"/>"#);
lucide!(
    STAR,
    "star",
    r#"<path d="m12 2.5 2.94 5.95 6.56.96-4.75 4.63 1.12 6.54L12 17.5l-5.87 3.08 1.12-6.54L2.5 9.41l6.56-.96Z"/>"#
);
lucide!(
    EYE,
    "eye",
    r#"<path d="M2.06 12.35a1 1 0 0 1 0-.7 10.75 10.75 0 0 1 19.88 0 1 1 0 0 1 0 .7 10.75 10.75 0 0 1-19.88 0"/><circle cx="12" cy="12" r="3"/>"#
);
lucide!(
    HASH,
    "hash",
    r#"<path d="M4 9h16"/><path d="M4 15h16"/><path d="M10 3 8 21"/><path d="m16 3-2 18"/>"#
);
lucide!(
    LINK,
    "link",
    r#"<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>"#
);
lucide!(
    ACTIVITY,
    "activity",
    r#"<path d="M3 12h4l3-9 4 18 3-9h4"/>"#
);
lucide!(
    FLAG,
    "flag",
    r#"<path d="M4 22V4a1 1 0 0 1 .4-.8A6 6 0 0 1 8 2c3 0 5 2 7.33 2q2 0 3.07-.8A1 1 0 0 1 20 4v10a1 1 0 0 1-.4.8A6 6 0 0 1 16 16c-3 0-5-2-8-2a6 6 0 0 0-4 1.53"/>"#
);
lucide!(
    COPY,
    "copy",
    r#"<rect width="14" height="14" x="8" y="8" rx="2"/><path d="M4 16a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2"/>"#
);

/// Every icon by its public name. Plugin icons (Wave 5A-2) first, then chrome icons.
const ICONS: &[(&str, &Icon)] = &[
    ("folder", &FOLDER),
    ("folder-open", &FOLDER_OPEN),
    ("file", &FILE),
    ("file-rust", &FILE_RUST),
    ("file-md", &FILE_MD),
    ("file-org", &FILE_ORG),
    ("file-toml", &FILE_TOML),
    ("file-json", &FILE_JSON),
    ("file-code", &FILE_CODE),
    ("function", &FUNCTION),
    ("struct", &STRUCT),
    ("enum", &ENUM),
    ("trait", &TRAIT),
    ("impl", &IMPL),
    ("module", &MODULE),
    ("constant", &CONSTANT),
    ("type", &TYPE),
    ("heading", &HEADING),
    ("symbol", &SYMBOL),
    ("list-tree", &LIST_TREE),
    ("check", &CHECK),
    ("circle", &CIRCLE),
    ("circle-dot", &CIRCLE_DOT),
    ("clock", &CLOCK),
    ("x", &X),
    ("alert", &ALERT),
    ("calendar", &CALENDAR),
    ("tag", &TAG),
    ("unlink", &UNLINK),
    ("arrow-down-left", &ARROW_DOWN_LEFT),
    ("arrow-up-right", &ARROW_UP_RIGHT),
    ("pencil", &PENCIL),
    ("bot", &BOT),
    ("terminal", &TERMINAL),
    // Chrome.
    ("search", &SEARCH),
    ("git-branch", &GIT_BRANCH),
    ("split", &SPLIT),
    ("maximize", &MAXIMIZE),
    ("zen", &ZEN),
    ("sliders", &SLIDERS),
    ("sparkles", &SPARKLES),
    ("bell", &BELL),
    ("chevron-right", &CHEVRON_RIGHT),
    ("chevron-down", &CHEVRON_DOWN),
    ("panel-right", &PANEL_RIGHT),
    ("layers", &LAYERS),
    ("book-open", &BOOK_OPEN),
    ("network", &NETWORK),
    ("plus", &PLUS),
    ("file-plus", &FILE_PLUS),
    ("keyboard", &KEYBOARD),
    ("palette", &PALETTE),
    ("rotate-ccw", &ROTATE_CCW),
    ("download", &DOWNLOAD),
    ("pause", &PAUSE),
    ("history", &HISTORY),
    ("compass", &COMPASS),
    ("zoom-in", &ZOOM_IN),
    ("zoom-out", &ZOOM_OUT),
    ("info", &INFO),
    ("circle-check", &CIRCLE_CHECK),
    ("circle-x", &CIRCLE_X),
    ("dot", &DOT),
    ("upload", &UPLOAD),
    ("minus", &MINUS),
    ("git-commit", &GIT_COMMIT),
    ("archive", &ARCHIVE),
    ("circle-help", &CIRCLE_HELP),
    ("refresh-cw", &REFRESH),
    ("undo", &UNDO),
    ("trash", &TRASH),
    ("code", &CODE),
    ("typeface", &TYPE_FACE),
    ("git-pull-request", &GIT_PULL_REQUEST),
    ("git-merge", &GIT_MERGE),
    ("message-square", &MESSAGE_SQUARE),
    ("external-link", &EXTERNAL_LINK),
    ("bar-chart", &BAR_CHART),
    ("table", &TABLE),
    ("file-text", &FILE_TEXT),
    ("inbox", &INBOX),
    ("text", &TEXT),
    ("list", &LIST),
    ("list-checks", &LIST_CHECKS),
    ("timer", &TIMER),
    ("play", &PLAY),
    ("star", &STAR),
    ("eye", &EYE),
    ("hash", &HASH),
    ("link", &LINK),
    ("activity", &ACTIVITY),
    ("flag", &FLAG),
    ("copy", &COPY),
];

/// Other names people and agents use for the same icons.
const ALIASES: &[(&str, &str)] = &[
    ("triangle-alert", "alert"),
    ("warning", "alert"),
    ("shield-alert", "alert"),
    ("circle-alert", "alert"),
    ("settings", "sliders"),
    ("scroll-text", "file-text"),
    ("calendar-range", "calendar"),
    ("list-todo", "list-checks"),
    ("chart-column", "bar-chart"),
    ("trash-2", "trash"),
    ("help-circle", "circle-help"),
];

/// Whether `name` draws an icon. Unknown names leave an empty space.
#[must_use]
pub fn icon_exists(name: &str) -> bool {
    lookup(name).is_some()
}

/// Every icon name, without the other names some of them have.
pub fn icon_names() -> impl Iterator<Item = &'static str> {
    ICONS.iter().map(|(name, _)| *name)
}

/// The icons plugins may name (`UiNode::icon`), as Wave 5A-2 defined them.
#[cfg(test)]
pub(crate) const PLUGIN_ICONS: &[&str] = &[
    "folder",
    "folder-open",
    "file",
    "file-rust",
    "file-md",
    "file-org",
    "file-toml",
    "file-json",
    "file-code",
    "function",
    "struct",
    "enum",
    "trait",
    "impl",
    "module",
    "constant",
    "type",
    "heading",
    "symbol",
    "list-tree",
    "check",
    "circle",
    "circle-dot",
    "clock",
    "x",
    "alert",
    "calendar",
    "tag",
    "unlink",
    "arrow-down-left",
    "arrow-up-right",
    "pencil",
    "bot",
    "terminal",
];

/// The icon called `name`, if Zeile knows it.
#[must_use]
pub(crate) fn lookup(name: &str) -> Option<&'static Icon> {
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name, |(_, name)| name);
    ICONS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, icon)| *icon)
}

/// Icon `name` drawn `size` points square in `color`. Unknown names reserve the space but
/// draw nothing, so rows stay aligned.
pub(crate) fn glyph(name: &str, size: f32, color: Color) -> El {
    match lookup(name) {
        Some(i) => icon(i, size).color(color).shrink_by(0.0),
        None => el().size(size, size).shrink_by(0.0),
    }
}

/// The icon name for a file name or path, by extension.
#[must_use]
pub(crate) fn file_icon(name: &str) -> &'static str {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let ext = file
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" => "file-rust",
        "md" | "markdown" | "mdx" => "file-md",
        "org" => "file-org",
        "toml" => "file-toml",
        "json" | "jsonc" | "json5" => "file-json",
        "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "c" | "h" | "cpp" | "hpp" | "sh" | "bash"
        | "zsh" | "fish" | "mr" | "lua" | "rb" | "java" | "kt" | "swift" | "zig" | "nix"
        | "yaml" | "yml" | "html" | "css" | "sql" => "file-code",
        _ => "file",
    }
}

/// The icon name for a document language.
#[must_use]
pub(crate) fn language_icon(lang: LanguageId) -> &'static str {
    match lang {
        LanguageId::Rust => "file-rust",
        LanguageId::Markdown => "file-md",
        LanguageId::Org => "file-org",
        LanguageId::Toml => "file-toml",
        LanguageId::Json => "file-json",
        LanguageId::Plain => "file",
        _ => "file-code",
    }
}

/// A quiet type tint for a file icon: Rust orange, Markdown blue, Org green, data amber.
#[must_use]
pub(crate) fn file_tone(t: &Theme, icon_name: &str) -> Color {
    match icon_name {
        "file-rust" => t.number,
        "file-md" => t.function,
        "file-org" => t.string,
        "file-toml" | "file-json" => t.type_,
        "file-code" => t.keyword,
        "folder" | "folder-open" => t.accent,
        _ => t.muted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quoted names after `mark` in the files with `ending` under `dir`.
    fn named(dir: &std::path::Path, ending: &str, mark: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                named(&path, ending, mark, out);
            } else if path.extension().is_some_and(|e| e == ending) {
                let text = std::fs::read_to_string(&path).unwrap();
                out.extend(
                    text.split(mark)
                        .skip(1)
                        .filter_map(|rest| Some(rest.split_once('"')?.0.to_owned())),
                );
            }
        }
    }

    #[test]
    fn every_icon_zeile_and_its_plugins_name_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut names = Vec::new();
        for dir in ["../../plugins", "../../examples"] {
            named(&root.join(dir), "mr", "icon: \"", &mut names);
        }
        named(&root.join("src"), "rs", "glyph(\"", &mut names);
        assert!(names.len() > 50);
        // A drawing says with `drag…` in this field how it may be dragged.
        names.retain(|n| {
            !n.is_empty() && n != "not-an-icon" && !n.starts_with("drag") && !icon_exists(n)
        });
        assert_eq!(names, Vec::<String>::new());
    }

    #[test]
    fn other_names_lead_to_an_icon_and_hide_none() {
        for (alias, name) in ALIASES {
            assert!(ICONS.iter().any(|(n, _)| n == name), "{name}");
            assert!(!ICONS.iter().any(|(n, _)| n == alias), "{alias}");
        }
    }

    #[test]
    fn every_plugin_icon_resolves_and_unknown_names_draw_nothing() {
        for name in PLUGIN_ICONS {
            assert!(lookup(name).is_some(), "{name} is missing");
        }
        assert!(lookup("../../etc/passwd").is_none());
        assert!(lookup("").is_none());
        assert!(lookup("FOLDER").is_none());
        let _ = glyph("not-an-icon", 14.0, Color::WHITE);
    }

    #[test]
    fn icon_names_are_unique_kebab_case_with_a_view_box() {
        let mut seen = std::collections::BTreeSet::new();
        for (name, icon) in ICONS {
            assert!(seen.insert(*name), "{name} twice");
            assert!(
                name.split('-').all(|w| !w.is_empty()
                    && w.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())),
                "{name}"
            );
            assert_eq!(icon.view_box(), Some([0.0, 0.0, 24.0, 24.0]), "{name}");
            assert!(icon.body.starts_with("<g ") && icon.body.ends_with("</g>"));
        }
    }

    #[test]
    fn files_map_to_type_icons() {
        assert_eq!(file_icon("src/config.rs"), "file-rust");
        assert_eq!(file_icon("notes/Plan.MD"), "file-md");
        assert_eq!(file_icon("todo.org"), "file-org");
        assert_eq!(file_icon("Cargo.toml"), "file-toml");
        assert_eq!(file_icon("a/b/c.json"), "file-json");
        assert_eq!(file_icon("main.py"), "file-code");
        assert_eq!(file_icon("LICENSE"), "file");
        assert_eq!(language_icon(LanguageId::Org), "file-org");
    }
}
