//! The application: two panels (Midnight Commander style), the quick view, the dialogs, the jobs, and the
//! keys that drive them.

mod buttons;
mod dialogs;
mod draw;
mod jobs;
pub mod keymap;
mod keys;
mod pluginapi;
mod remote;

pub use keymap::{Btn, Keymap, Pos, What, parse_pos};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use crossterm::style::Attribute;
use lvim_fuzzy_ui::canvas::{Canvas, Rect, str_width, truncate};
use lvim_fuzzy_ui::filepreview::Loader;
use lvim_fuzzy_ui::lvim::Look;
use lvim_fuzzy_ui::nvim::Nvim;
use lvim_fuzzy_ui::theme::Style;

use crate::config::{Config, Delete, PreviewKind};
use crate::fsx::{self, Kind};
use crate::ops::{self, Conflict, Job, JobKind, Report};
use crate::panel::{Panel, Place};
use crate::term::Term;

/// A plugin function to call: the plugin's name and the function.
#[derive(Clone, Debug)]
struct PluginCall {
    plugin: String,
    call: String,
    /// A note the plugin handed itself (`data` of an instruction): the call gets it back as `ctx.data`.
    data: Option<String>,
}

/// What a text-input dialog does with its text.
#[derive(Clone, Debug)]
enum InputAction {
    /// The text goes to a plugin function (an `input` instruction).
    Plugin(PluginCall),
    Mkdir,
    NewFile,
    Rename(PathBuf),
    /// The name of the current tab (empty: back to the directory's name).
    TabName,
    CopyTo(Vec<PathBuf>),
    MoveTo(Vec<PathBuf>),
    Mark(bool),
    Goto,
    /// the command goes to the shell under the panels, which is shown
    Shell,
    Chmod(Vec<PathBuf>),
    Chown(Vec<PathBuf>),
    Compress(PathBuf, Vec<String>),
    /// links to these in this directory; `relative`: the link holds a relative path (Tab toggles)
    Symlink {
        targets: Vec<PathBuf>,
        dir: PathBuf,
        relative: bool,
    },
    /// the permissions of these remote paths
    RemoteChmod {
        remote: String,
        paths: Vec<String>,
    },
    /// the owner and group of these remote paths
    RemoteChown {
        remote: String,
        paths: Vec<String>,
    },
    /// a symbolic link in a remote directory to this path
    RemoteLink {
        remote: String,
        dir: String,
        target: String,
    },
    /// a new file / directory in a remote directory (a name ending in / is a directory)
    RemoteNew {
        remote: String,
        dir: String,
    },
    /// rename inside a remote
    RemoteRename {
        remote: String,
        path: String,
    },
    /// the buffer pasted with a target the user edits (may end in a rename mask); `cut`: the buffer is emptied
    PasteTo(Vec<PathBuf>, bool),
    /// where a symbolic link points now (the link at this path of this machine is made again)
    Retarget {
        path: PathBuf,
    },
    /// the same for a link on a remote
    RemoteRetarget {
        remote: String,
        path: String,
    },
    /// a name for the place the panel is in, kept as a bookmark (`remote`: it is a directory of that remote)
    BookmarkAdd {
        remote: Option<String>,
        path: String,
    },
    /// a new name for a kept bookmark
    BookmarkRename {
        old: String,
    },
}

/// A row of the info dialog: a label and the value's pieces, each with the theme colour it is drawn in (`mode`: the
/// permissions as the listing draws them).
struct InfoRow {
    label: &'static str,
    value: Vec<(String, &'static str)>,
}

/// The users and groups of a remote machine (what `users` of the plugin answered): the owner dialog is made of them.
#[derive(Clone, Debug, Default)]
struct RemoteIds {
    remote: String,
    /// name, uid, primary gid
    users: Vec<(String, u32, u32)>,
    /// name, gid, members
    groups: Vec<(String, u32, Vec<String>)>,
}

impl RemoteIds {
    /// The people of a group: the ones it lists and the ones whose primary group it is.
    fn members(&self, group: &str) -> Vec<String> {
        let Some((_, gid, listed)) = self.groups.iter().find(|(n, _, _)| n == group) else { return Vec::new() };
        let mut v = listed.clone();
        v.extend(self.users.iter().filter(|(_, _, g)| g == gid).map(|(n, _, _)| n.clone()));
        v.sort();
        v.dedup();
        v
    }
}

/// What a yes/no dialog confirms.
#[derive(Clone, Debug)]
enum ConfirmAction {
    /// Yes calls a plugin function (a `confirm` instruction).
    Plugin(PluginCall),
    Delete(Vec<PathBuf>, bool),
    /// delete these (path, is a directory) of a remote for good
    RemoteRm {
        remote: String,
        items: Vec<(String, bool)>,
    },
    /// delete a saved connection
    Purge(Vec<crate::trash::Item>),
    EmptyTrash,
}

enum Dialog {
    /// A form a plugin asked for (`form` instruction): the fields (some only for some values of another), what is typed, the line in focus (the fields
    /// that show, then OK and Cancel), an open drop-down, and the plugin to call with the values.
    Form {
        spec: crate::plugins::FormSpec,
        vals: std::collections::BTreeMap<String, String>,
        focus: usize,
        open: Option<SiteList>,
        from: PluginCall,
    },
    /// `vi`: the facts of a file, each in its own colour
    Info {
        title: String,
        rows: Vec<InfoRow>,
    },
    /// the task manager: the running operations; `x` cancels the selected one
    Tasks {
        sel: usize,
    },
    Input {
        title: String,
        value: String,
        cur: usize,
        action: InputAction,
    },
    Confirm {
        title: String,
        lines: Vec<String>,
        action: ConfirmAction,
    },
    Conflict {
        target: PathBuf,
        answer: Sender<(Conflict, bool)>,
    },
    Message {
        title: String,
        lines: Vec<String>,
    },
    /// Ctrl-c m: the permissions, as a field (octal or symbolic) and as ticks; each follows the other.
    Mode {
        paths: Vec<PathBuf>,
        /// the remote the paths are of (remote paths), when it is a remote panel's
        remote: Option<String>,
        value: String,
        cur: usize,
        /// the mode the field is read against (symbolic `u+x` is relative to it)
        base: u32,
        is_dir: bool,
        /// what the ticks show: the field's mode when it reads, else the last one that did
        bits: u32,
        /// 0 = the field, 1..=12 = a tick (MODE_BITS)
        focus: usize,
    },
    /// Ctrl-c O: the owner and the group, each a drop-down of the real users / groups.
    Owner {
        paths: Vec<PathBuf>,
        users: Vec<String>,
        groups: Vec<String>,
        user: usize,
        group: usize,
        /// the people of the chosen group: the user drop-down lists only them
        members: Vec<String>,
        /// the remote machine the lists are of (the paths are then remote paths)
        remote: Option<RemoteIds>,
        /// 0 = group, 1 = user, 2 = OK, 3 = Cancel
        focus: usize,
        /// an open drop-down: (the query typed, the selected row among the matches)
        open: Option<(String, usize)>,
    },
    /// Ctrl-c v: the columns beside the names, as ticks (they change at once).
    Columns {
        sel: usize,
    },
    /// `oS`: the settings that are kept (which notifications show, the key hints, the desktop clipboard): a tick each, written as it is ticked
    Settings {
        tab: usize,
        sel: usize,
    },
    /// A list to pick from with a search field (`/` or Ctrl-f types, Esc stops typing): the bookmarks. The keys of the list's items work
    /// when it is not typed in (Enter, `o`, `d`, `r` …).
    /// `cells`: for a list whose rows are columns (a plugin's), one row of (text, colour) per item, aligned under each other; else empty.
    Pick {
        title: String,
        items: Vec<(String, MenuItem)>,
        cells: Vec<Vec<(String, String)>>,
        query: String,
        sel: usize,
        typing: bool,
    },
    /// A list to pick from: the user actions (F9), the git lists.
    Menu {
        title: String,
        items: Vec<(String, MenuItem)>,
        sel: usize,
    },
}

/// The ticks of the permissions dialog: owner r w x, group r w x, others r w x, setuid, setgid, sticky.
const MODE_BITS: [u32; 12] = [0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001, 0o4000, 0o2000, 0o1000];

#[derive(Clone, Debug)]
enum MenuItem {
    /// A `menu` instruction's entry: the plugin function to call, with an optional argument.
    /// The call, its argument, the item's own keys, and what Enter is called on the button.
    Plugin(PluginCall, Option<String>, Vec<crate::plugins::ItemKey>, String),
    Dir(PathBuf),
    /// A line of the list of notifications (nothing to do with it).
    Note,
    /// A way to print the choice (the output menu): the letter of the form; Enter does it and lvc ends.
    /// An index into `App::actions`.
    Action(usize),
    /// A built-in operation (the F9 menu lists them before the user actions).
    Builtin(Builtin),
    /// Another instance (Ctrl-c I), then what to do with it.
    Peer(crate::instances::Peer),
    PeerDo(crate::instances::Peer, PeerDo),
    /// A kept place: Enter goes there, `o` in the other panel, `d` deletes it, `r` renames it.
    Bookmark(crate::config::Bookmark),
    /// A kept place to be deleted (`bd`): Enter removes it.
    BookmarkDelete(String),
    /// A kept place to be renamed (`br`): Enter asks for the new name.
    BookmarkRenameAsk(String),
    /// `aO`: a program to open the file with (the open plugin's list): Enter opens it with it, `d` makes it the default for
    /// the file's extension. `command` None: lvc's editor.
    OpenWith { path: PathBuf, engine: String, label: String, command: Option<String> },
}

#[derive(Clone, Copy, Debug)]
enum PeerDo {
    /// this panel goes to its directory
    GoThere,
    /// it goes to this panel's directory
    BringHere,
    /// copy / move the marked items into its directory
    Copy,
    Move,
}

#[derive(Clone, Copy, Debug)]
enum Builtin {
    Copy,
    Move,
    Rename,
    NewFile,
    Trash,
    Delete,
    Chmod,
    Chown,
    Compress,
    Extract,
    Edit,
    View,
    Find,
    Grep,
    Goto,
    Bookmarks,
    Shell,
    TrashView,
    Hidden,
    Long,
    Sort,
    Swap,
    Undo,
    Reload,
    Notifications,
    /// The settings panel.
    Settings,
    /// Print the folder of the choice (the marked entries, or the one under the cursor) and leave: `cd "$(lvc)"`.
    Cd,
    Help,
}

/// The commands after Ctrl-c, as the which-key bar shows them: (key, label, where: 0 = everywhere,
/// 1 = in a directory, 2 = in the trash).
const CHORDS: &[(&str, &str, u8, &str)] = &[
    ("f", "find files", 1, "find"),
    ("g", "grep", 1, "grep"),
    ("c", "directory", 0, "goto"),
    ("b", "list", 0, "bookmarks"),
    ("x", "run command", 1, "shell"),
    ("{", "shell", 0, "subshell"),
    ("t", "trash", 0, "trash-view"),
    ("r", "restore", 2, "restore"),
    ("e", "empty trash", 2, "empty-trash"),
    ("m", "mode", 1, "chmod"),
    ("O", "owner", 1, "chown"),
    ("z", "compress", 1, "compress"),
    ("e", "extract", 1, "extract"),
    ("u", "undo", 0, "undo"),
    ("a", "mark all", 0, "mark-all"),
    ("*", "invert marks", 0, "invert-marks"),
    ("+", "mark glob", 0, "mark-glob"),
    ("-", "unmark glob", 0, "unmark-glob"),
    ("h", "hidden", 0, "hidden"),
    ("l", "long view", 0, "long"),
    ("v", "columns", 0, "columns"),
    ("n", "new tab", 0, "new-tab"),
    (";", "file info", 0, "info"),
    ("G", "my computer", 0, "local"),
    ("Z", "zoom", 0, "zoom"),
    ("B", "add", 0, "bookmark-add"),
    ("W", "delete", 0, "bookmark-delete"),
    ("X", "retarget", 1, "retarget"),
    ("N", "rename", 0, "bookmark-rename"),
    ("V", "view file", 0, "viewer"),
    ("A", "open with", 1, "open-with"),
    ("R", "refresh", 0, "refresh"),
    ("U", "redo", 0, "redo"),
    ("/", "sync browsing", 0, "sync"),
    ("!", "tasks", 0, "tasks"),
    ("P", "cd to the choice", 0, "cd"),
    ("T", "notifications", 0, "notifications"),
    ("M", "play", 0, "play"),
    ("C", "settings", 0, "settings"),
    ("=", "compare", 1, "compare"),
    ("@", "copy files", 1, "yank"),
    ("#", "cut files", 1, "cut"),
    ("$", "paste here", 1, "paste"),
    ("%", "paste other", 1, "paste-other"),
    ("^", "paste symlinks", 1, "paste-link"),
    ("&", "paste hardlinks", 1, "paste-hard"),
    ("_", "paste renamed", 1, "paste-rename"),
    ("~", "paste copies", 1, "paste-copy"),
    ("`", "paste clipboard", 1, "paste-clipboard"),
    ("|", "show buffer", 0, "buffer-view"),
    ("\\", "clear buffer", 0, "buffer-drop"),
    (")", "next tab", 0, "tab-next"),
    ("(", "previous tab", 0, "tab-prev"),
    (",", "rename tab", 0, "rename-tab"),
    ("<", "tab left", 0, "tab-left"),
    (">", "tab right", 0, "tab-right"),
    ("I", "other lvc", 0, "instances"),
    ("w", "close tab", 0, "close-tab"),
    ("y", "copy path", 0, "copy-path"),
    ("Y", "copy name", 0, "copy-name"),
    ("D", "copy dir", 0, "copy-dir"),
    ("L", "symlink", 1, "symlink"),
    ("s", "sort", 0, "sort"),
    ("S", "reverse", 0, "reverse"),
    ("p", "swap panels", 0, "swap"),
    ("o", "send dir", 0, "dir-to-other"),
    ("i", "same place", 0, "here-to-other"),
    ("[", "back", 0, "back"),
    ("]", "forward", 0, "forward"),
    ("r", "reload", 1, "reload"),
    ("?", "help", 0, "keys-help"),
    ("H", "hide bar", 0, "hints"),
    ("q", "quit", 0, "exit"),
];

/// The key groups: a first letter, then the command's letter (`tn` next tab, `ma` mark all). Each entry is
/// (key, what it does): a name of `config::COMMANDS`, or one of the few the group handles itself
/// (`top`, `tab 1..9`). The bottom row shows the groups, a group's popup its keys; `[keys]` still moves any
/// command to a key of its own.
/// A group of commands: its key, its title, and its (key, command) pairs.
pub type Group = (char, &'static str, &'static [(&'static str, &'static str)]);
pub const GROUPS: &[Group] = &[
    (
        't',
        "tabs",
        &[
            ("N", "new-tab"),
            ("n", "tab-next"),
            ("p", "tab-prev"),
            ("d", "close-tab"),
            ("e", "rename-tab"),
            ("<", "tab-left"),
            (">", "tab-right"),
            ("i", "instances"),
        ],
    ),
    ('m', "marks", &[("a", "mark-all"), ("*", "invert-marks"), ("+", "mark-glob"), ("-", "unmark-glob")]),
    (
        'a',
        "actions",
        &[
            ("z", "compress"),
            ("e", "extract"),
            ("m", "chmod"),
            ("o", "chown"),
            ("L", "symlink"),
            ("l", "retarget"),
            ("x", "shell"),
            ("O", "open-with"),
            ("u", "undo"),
            ("U", "redo"),
            ("s", "subshell"),
            ("r", "restore"),
            ("E", "empty-trash"),
            ("q", "exit"),
        ],
    ),
    ('y', "yank", &[("y", "yank"), ("x", "cut"), ("p", "copy-path"), ("n", "copy-name"), ("d", "copy-dir")]),
    (
        'p',
        "paste",
        &[
            ("p", "paste"),
            ("o", "paste-other"),
            ("l", "paste-link"),
            ("h", "paste-hard"),
            ("r", "paste-rename"),
            ("c", "paste-copy"),
            ("m", "paste-clipboard"),
            ("v", "buffer-view"),
            ("d", "buffer-drop"),
        ],
    ),
    ('f', "find", &[("f", "find"), ("g", "grep")]),
    (
        'g',
        "go",
        &[
            ("g", "top"),
            ("c", "goto"),
            ("t", "trash-view"),
            ("[", "back"),
            ("]", "forward"),
            ("o", "dir-to-other"),
            ("i", "here-to-other"),
            ("G", "local"),
            ("?", "keys-help"),
        ],
    ),
    (
        'o',
        "operations",
        &[
            ("c", "copy"),
            ("m", "move"),
            ("r", "refresh"),
            ("R", "rename-tab"),
            ("N", "rename"),
            ("s", "here-to-other"),
            ("n", "new"),
            ("e", "edit"),
            ("d", "trash"),
            ("D", "delete"),
            ("o", "menu"),
            ("t", "tasks"),
            ("p", "cd"),
            ("i", "notifications"),
            ("S", "settings"),
        ],
    ),
    ('b', "bookmarks", &[("a", "bookmark-add"), ("d", "bookmark-delete"), ("l", "bookmarks"), ("r", "bookmark-rename")]),
    (
        'v',
        "view",
        &[
            ("v", "view"),
            ("p", "play"),
            ("i", "info"),
            ("z", "zoom"),
            ("f", "viewer"),
            ("d", "compare"),
            ("b", "sync"),
            ("c", "columns"),
            ("l", "long"),
            ("h", "hidden"),
            ("s", "sort"),
            ("S", "reverse"),
            ("w", "swap"),
            ("r", "reload"),
            ("H", "hints"),
        ],
    ),
];

/// An archive being unpacked into the cache so a panel can enter it.
/// Tab completion on the command line: where the word starts (chars), what can replace it, which one is in, and how
/// long what stands there now is.
struct Comp {
    start: usize,
    cands: Vec<String>,
    idx: Option<usize>,
    len: usize,
}

/// The fields of a form that show now: those with no `when`, or whose `when` field has one of the values.
fn form_visible(spec: &crate::plugins::FormSpec, vals: &std::collections::BTreeMap<String, String>) -> Vec<usize> {
    spec.fields.iter().enumerate().filter(|(_, f)| f.when.iter().all(|(k, ok)| vals.get(k).is_some_and(|v| ok.contains(v)))).map(|(i, _)| i).collect()
}

/// An open drop-down of the form: (shown, value) rows, the selected one, the filter typed.
#[derive(Clone)]
struct SiteList {
    items: Vec<(String, String)>,
    sel: usize,
    query: String,
}

impl SiteList {
    fn matches(&self) -> Vec<usize> {
        let q = self.query.to_lowercase();
        self.items.iter().enumerate().filter(|(_, (shown, _))| shown.to_lowercase().contains(&q)).map(|(i, _)| i).collect()
    }
}

/// What redo does again (what undo took back).
#[derive(Clone)]
enum Redo {
    /// move `from` to `to` again
    Move { from: PathBuf, to: PathBuf },
    /// move this path to the trash again
    Trash(PathBuf),
    /// put this trashed item back again
    Restore(crate::trash::Item),
}

/// What is done with a remote file once its copy is in the cache.
#[derive(Clone)]
enum AfterFetch {
    /// nothing: the quick view finds the copy by itself
    Preview,
    /// open it as a local file is opened
    Open,
    /// unpack the archive into this directory
    Extract(PathBuf),
    /// enter the archive as a directory
    Archive,
    /// edit it, then put it back when it changed: (remote, path in it)
    Edit(String, String),
}

/// A download to the cache on its way.
struct Fetch {
    cache: PathBuf,
    /// (remote, path, size, mtime) of the file: what `fetch_failed` is keyed by
    key: (String, String, u64, i64),
    then: AfterFetch,
}

/// What a call to the remote plugin was for.
enum RemoteTask {
    /// the listing of a panel's directory
    List,
    /// the users and groups of the remote machine, for the owner dialog of these remote paths (and the entry's owner ids)
    Users { remote: String, paths: Vec<String>, owner: (u32, u32) },
}

struct ArcEnter {
    /// the job that unpacks it
    job: u32,
    tab: usize,
    panel: usize,
    archive: PathBuf,
    root: PathBuf,
}

/// Visual mode: marks follow the cursor from where `V` was pressed.
struct Visual {
    tab: usize,
    panel: usize,
    anchor: usize,
    base: std::collections::BTreeSet<String>,
}

/// What a group's second key means.
enum GroupHit {
    Top,
    Tab(usize),
    /// the command's canonical key (after the leader)
    Command(KeyCode),
    /// an F-key action (`view`): its own F-key
    Fkey(KeyEvent),
    /// an operation the app serves for a plugin's button (`git-stage` …)
    /// a sub-group of the group: its key
    Sub(char),
    /// a button a plugin put there: its action
    Plugin(usize),
    None,
}

impl App {
    fn group_command(&self, g: char, sub: Option<char>, c: char) -> GroupHit {
        if g == 't' && sub.is_none() && ('1'..='9').contains(&c) {
            return GroupHit::Tab(c as usize - '1' as usize);
        }
        // every button — the app's, a plugin's — is in the one map
        if let Some(b) = self.keymap.find(g, sub, c) {
            return match &b.what {
                What::Command(name) => self.command_hit(name),
                What::Action(i) => GroupHit::Plugin(*i),
            };
        }
        if sub.is_none() && self.keymap.has_sub(g, c) && self.sub_visible(g, c) {
            return GroupHit::Sub(c);
        }
        GroupHit::None
    }

    /// What a command of the app by its name is to the key handler.
    fn command_hit(&self, name: &str) -> GroupHit {
        if name == "top" {
            return GroupHit::Top;
        }
        if let Some((_, _, canon)) = self.fkeys.iter().find(|(n, _, _)| n == &name) {
            return GroupHit::Fkey(KeyEvent::new(canon.code, canon.modifiers));
        }
        let Some((_, def)) = crate::config::COMMANDS.iter().find(|(n, _)| *n == name) else { return GroupHit::None };
        match crate::plugins::KeySpec::parse(def) {
            Some(ks) => GroupHit::Command(ks.code),
            None => GroupHit::None,
        }
    }

    /// Does the button make sense now? One that does not is not shown (and does not work).
    fn btn_visible(&self, b: &Btn) -> bool {
        match &b.what {
            What::Command(name) => {
                if !self.makes_sense(name) {
                    return false;
                }
                // the way back to this machine is only there on a remote
                if name == "local" && self.p().remote().is_none() {
                    return false;
                }
                let place = if self.p().is_trash() { 2 } else { 1 };
                self.fkeys.iter().any(|(n, _, _)| n == name)
                    || name == "top"
                    || CHORDS.iter().filter(|(_, _, _, n)| n == name).any(|(_, _, p, _)| *p == 0 || *p == place)
            }
            What::Action(i) => self.actions.get(*i).is_none_or(|a| self.when_ok(a)),
        }
    }

    /// Does the command have something to act on now: a sound or a video to play, an archive to unpack, a link to retarget, files
    /// in the buffer to paste, another tab, a step to undo, a place to go back to … Commands this does not name always do.
    fn makes_sense(&self, name: &str) -> bool {
        let p = self.p();
        let cur = p.current().filter(|e| !e.is_parent());
        let local = p.remote().is_none() && !p.is_trash();
        match name {
            "play" => local
                && cur.is_some_and(|e| !e.is_dir())
                && p.current_path().is_some_and(|path| {
                    matches!(lvim_fuzzy_ui::media::kind_of(&path), Some(lvim_fuzzy_ui::media::Kind::Audio | lvim_fuzzy_ui::media::Kind::Video))
                }),
            "extract" => cur.is_some_and(|e| !e.is_dir() && crate::archive::format(&e.name).is_some()),
            "retarget" => local && cur.is_some_and(|e| e.target.is_some()),
            "viewer" => cur.is_some_and(|e| !e.is_dir()),
            "open-with" => local && cur.is_some_and(|e| !e.is_dir()),
            "info" => cur.is_some(),
            "chmod" | "chown" | "symlink" | "compress" | "yank" | "cut" | "copy-path" | "copy-name" => !p.targets().is_empty(),
            "paste" | "paste-other" | "paste-link" | "paste-hard" | "paste-rename" | "paste-copy" | "buffer-view" | "buffer-drop" => {
                !crate::config::load_buffer().paths.is_empty()
            }
            "unmark-glob" => !p.marked.is_empty(),
            "tab-next" | "tab-prev" | "tab-left" | "tab-right" | "close-tab" => self.tabs.len() > 1,
            "back" => p.can_back(),
            "forward" => p.can_forward(),
            "undo" => !self.undo.is_empty(),
            "redo" => !self.redo.is_empty(),
            "bookmark-delete" | "bookmark-rename" => !crate::config::load_bookmarks().is_empty(),
            _ => true,
        }
    }

    /// Is there a button in the sub-group that can be used?
    fn sub_visible(&self, g: char, s: char) -> bool {
        self.keymap.items(g, Some(s)).any(|b| self.btn_visible(b))
    }

    /// Is there a button in the group (or its sub-groups) that can be used?
    fn group_visible(&self, g: char) -> bool {
        self.keymap.btns.iter().any(|b| b.group == g && self.btn_visible(b))
    }

    /// The map of the keys, made at start (the app's commands and the plugins' buttons, with what the config moved).
    pub fn set_keymap(&mut self, km: Keymap) {
        self.keymap = km;
    }
}

/// The label of one of the app's own commands on its button.
pub fn core_label(name: &str, delete: Delete) -> String {
    match name {
        "view" => "quick view".into(),
        "top" => "top".into(),
        "trash" => {
            if delete == Delete::Trash {
                "trash".into()
            } else {
                "delete".into()
            }
        }
        "delete" => "erase".into(),
        _ => CHORDS.iter().find(|(_, _, _, n)| *n == name).map(|(_, lab, _, _)| lab.to_string()).unwrap_or_else(|| name.to_string()),
    }
}

/// The map of the keys: the app's own groups, the buttons of the actions (a plugin's, the config's), the places the config moved buttons to.
/// Every problem is returned (the app does not start on one).
pub fn build_keymap(actions: &[crate::plugins::Action], moves: &[(String, Pos)], delete: Delete) -> (Keymap, Vec<String>) {
    Keymap::build(GROUPS, &|n| core_label(n, delete), actions, moves)
}

const BUILTINS: &[(Builtin, &str, &str)] = &[
    (Builtin::Copy, "Copy", "o c"),
    (Builtin::Move, "Move", "o m"),
    (Builtin::Rename, "Rename", "o r"),
    (Builtin::NewFile, "New file or directory (name/)", "o n"),
    (Builtin::Trash, "Move to the trash", "o d"),
    (Builtin::Delete, "Delete for good", "o D"),
    (Builtin::Chmod, "Change the mode (permissions)", "a m"),
    (Builtin::Chown, "Change the owner and group", "a o"),
    (Builtin::Compress, "Compress", "a z"),
    (Builtin::Extract, "Extract", "a e"),
    (Builtin::Edit, "Edit", "o e"),
    (Builtin::View, "Quick view", "v v"),
    (Builtin::Find, "Find files (lvim-fuzzy)", "f f"),
    (Builtin::Grep, "Grep (lvim-fuzzy)", "f g"),
    (Builtin::Goto, "Go to a directory", "g c"),
    (Builtin::Bookmarks, "Bookmarks · recent", "b l"),
    (Builtin::Shell, "Run a command in the shell", "a x"),
    (Builtin::TrashView, "The trash", "g t"),
    (Builtin::Hidden, "Show / hide hidden files", "."),
    (Builtin::Long, "Long view", "v l"),
    (Builtin::Sort, "Sort order", "v s"),
    (Builtin::Swap, "Swap the panels", "v w"),
    (Builtin::Undo, "Undo", "a u"),
    (Builtin::Reload, "Reload", "v r"),
    (Builtin::Notifications, "Notifications", "o i"),
    (Builtin::Settings, "Settings", "o S"),
    (Builtin::Cd, "Leave in the folder of the choice (cd)", "o p"),
    (Builtin::Help, "Keys", "?"),
];

/// What a background user action reports back.
struct ActionDone {
    title: String,
    /// `control` output: one instruction per line.
    lines: Vec<String>,
    control: bool,
    reload: bool,
    ok: bool,
    err: String,
}

struct RunningJob {
    id: u32,
    job: Job,
    done: u64,
    total: u64,
    file: String,
    started: Instant,
}

/// A plugin's name for people: without the family prefix (`lvim-fuzzy-plugin-git` → `git`).
fn short_name(plugin: &str) -> String {
    plugin.strip_prefix("lvim-fuzzy-plugin-").unwrap_or(plugin).to_string()
}

/// The levels of a notification: (name, label on the chip, glyph, theme colour). The index is the level; the seconds a card stays are a setting.
const LEVELS: [(&str, &str, &str, &str); 6] = [
    ("debug", "DEBUG", "\u{f188}", "comment"),
    ("info", "INFO", "\u{f05a}", "blue"),
    ("status", "STATUS", "\u{f110}", "cyan"),
    ("success", "OK", "\u{f058}", "green"),
    ("warn", "WARN", "\u{f071}", "yellow"),
    ("error", "ERROR", "\u{f057}", "red"),
];

/// The level a name stands for (`info` when it is none).
fn level_of(name: &str) -> u8 {
    match name {
        "debug" | "trace" => 0,
        "status" | "progress" | "busy" => 2,
        "success" | "ok" | "done" => 3,
        "warn" | "warning" => 4,
        "error" | "err" | "fatal" => 5,
        _ => 1,
    }
}

/// A notification: on the screen as a card until `until`, and kept in the list (`oo` → Notifications).
#[derive(Clone)]
struct Toast {
    level: u8,
    /// Who or what it is about (a plugin's name); may be empty.
    title: String,
    text: String,
    time: String,
    until: Instant,
}

/// What the program prints when it ends (`--print-dir`).
pub struct Outcome {
    pub dir: Option<PathBuf>,
    /// The setting `cd_on_quit`: the shell function changes to `dir` on a plain quit too.
    pub cd_on_quit: bool,
    /// What the output menu chose to print (one per line), when it was used.
    pub print: Vec<String>,
}

/// The longest a change of the tabs or directories waits before it is saved (one write per this at most).
const STATE_SAVE_DELAY: Duration = Duration::from_secs(3);

pub struct App {
    /// Ctrl-c was pressed: the next key is a command (every command outside the F-keys is Ctrl-c <key>).
    chord: bool,
    /// Ctrl-c was pressed: the next `q` quits
    ctrl_c: bool,
    /// the F-key actions: (action, its key now, the key it stands for in the code: its default F-key)
    fkeys: Vec<(&'static str, crate::plugins::KeySpec, KeyEvent)>,
    /// `[keys]` for every other command: (name, the key it is on now, its default key).
    cmdkeys: Vec<(&'static str, crate::plugins::KeySpec, crate::plugins::KeySpec)>,
    /// a press made by lvc itself (a button of the bar): already the action's own F-key, not translated
    synthetic: bool,
    /// Ctrl-j: the focus is on the button bar (the F-keys), at this button; h / l move, Enter presses
    footer_focus: Option<usize>,
    /// Ctrl-k from the panels: the tab bar has the focus, this tab is lit
    tab_focus: Option<usize>,
    /// where the buttons were drawn (x from, x to, the F-key), for the mouse
    footer_btns: Vec<(u16, u16, char)>,
    /// the first button shown when the bar is longer than the screen
    footer_off: usize,
    footer_y: u16,
    /// Ctrl-c H: whether the bar of the Ctrl-c commands shows
    chord_hints: bool,
    /// the first letter of a key group, waiting for the second
    group: Option<char>,
    /// the command line's history (`:` / `ax`), and where Up / Down are in it
    shell_history: Vec<String>,
    hist_at: usize,
    comp: Option<Comp>,
    /// the client of the remote plugin (loaded when first needed), and what each call on its way is for
    remote: Option<lvim_fuzzy_plugin::Remote>,
    remote_tasks: std::collections::HashMap<u64, RemoteTask>,
    /// synchronized browsing (`vb`): the other panel goes where this one goes, one directory at a time
    sync_browse: bool,
    /// `vz`: the active panel has the whole screen
    zoom: bool,
    /// where the two panels meet, in percent of the width (drag the line with the mouse, or Shift-← / Shift-→)
    split: u16,
    /// the column of the line, as it was drawn
    split_x: u16,
    term_cols: u16,
    /// the line is being dragged
    drag_split: bool,
    /// the line moved with the keys and is not saved yet: it is saved once it has rested (a write per press would be a flood of files)
    split_dirty: Option<Instant>,
    /// Since when the tabs / directories differ from the saved state (saved once they have been still for a while).
    state_dirty: Option<Instant>,
    /// where the names start in the rows as they were drawn (the tooltip puts its text under them)
    name_x: std::cell::Cell<u16>,
    /// Ctrl-i: the whole name of the row under the cursor, as a tooltip over the list (any key hides it)
    tip: bool,
    /// vf: the file under the cursor on the whole screen (a viewer in place), closed with Esc / q
    viewer: bool,
    /// the downloads to the cache on their way (by job), the files being downloaded, the ones that failed, what waits to be done
    fetch_jobs: std::collections::HashMap<u32, Fetch>,
    fetching: std::collections::HashSet<PathBuf>,
    fetch_failed: std::collections::HashMap<(String, String, u64, i64), String>,
    /// Where the plugin keeps the copy of a remote file: (remote, path, size, mtime) → the file in the cache.
    /// What the places plugin says of each place: `kind` (`server`, `cloud`, `mount`) and `ssh` (`{host, user?, port?, key?}`) where it has one.
    place_info: std::collections::HashMap<String, serde_json::Value>,
    cache_memo: std::cell::RefCell<std::collections::HashMap<(String, String, u64, i64), PathBuf>>,
    after_fetch: Vec<(PathBuf, AfterFetch)>,
    /// the passwords typed this session (never written down), by connection
    /// the shell under the panels (`Ctrl-o`), alive between visits
    subshell: Option<crate::subshell::Subshell>,
    /// an archive being unpacked to be entered
    arc_enter: Option<ArcEnter>,
    /// `--chooser-file`: Enter on a file (or on the marks) writes the chosen paths here and quits
    chooser: Option<PathBuf>,
    /// `--keep-tabs`: a chooser run restores and saves the tabs like any other
    keep_tabs: bool,
    /// visual mode (`V`): the tab, the panel, the row it started on and the marks from before; the cursor's range is marked
    visual: Option<Visual>,
    cfg: Config,
    look: Look,
    panels: [Panel; 2],
    active: usize,
    /// the tabs: each two panels, the active one and the quick view; the current tab lives in `panels`
    /// / `active` / `quick`, its slot here is None
    tabs: Vec<Option<TabState>>,
    /// A tab's own name (Ctrl-c ,), by the tab's place; None = the name of the active panel's directory.
    tab_names: Vec<Option<String>>,
    /// What the last save was for (tabs, their names and directories, the current one): saved again when it changes.
    saved_sig: String,
    tab: usize,
    /// where the tab names were drawn on the title bar (x from, x to, tab), for the mouse
    tab_btns: std::cell::RefCell<Vec<(u16, u16, usize)>>,
    /// F2: the preview takes the place of the inactive panel.
    quick: bool,
    /// for the other instances: this one's socket, and what it answers to `status`
    _server: Option<crate::instances::Server>,
    status: std::sync::Arc<std::sync::Mutex<String>>,
    /// the columns beside the names (Ctrl-c v); remembered with the quick view
    cols: crate::config::Cols,
    /// how many entries a directory holds, for the size column: path → (its mtime, the count)
    dir_counts: DirCounts,
    dialog: Option<Dialog>,
    /// the operations running at once (the task manager, `ot`, lists them); each is its own thread
    jobs: Vec<RunningJob>,
    next_job: u32,
    /// conflicts a job asked about while another dialog was open
    asks: std::collections::VecDeque<(PathBuf, std::sync::mpsc::Sender<(ops::Conflict, bool)>)>,
    /// The cards on the screen, oldest first.
    toasts: Vec<Toast>,
    /// Every notification made (the plugins' and the app's): newest last.
    notes: Vec<Toast>,
    /// The badges plugins show at the right of the title bar: plugin → (text, colour).
    badges: std::collections::BTreeMap<String, (String, String)>,
    help: bool,
    /// The help's selected row and its scroll.
    help_sel: usize,
    help_off: usize,
    /// The terminal's height at the last frame (the help's page size).
    term_rows: usize,
    loader: Loader,
    nvim: Option<Nvim>,
    nvim_failed: bool,
    /// The file the preview shows, and its scroll.
    pv_path: Option<String>,
    /// media previews (pictures + lines), made off the UI thread; the same component lfz uses
    /// Draws the plugins' answers (and keeps the picture on the terminal): the component lfz uses too.
    drawer: lvim_fuzzy_ui::provided::Drawer,
    /// The sound or video playing in the preview (`v p`), and whether its keys are on (Esc leaves them, the sound
    /// goes on); it stops when the cursor leaves the file.
    player: lvim_player::view::View,
    player_mode: bool,
    /// Where the preview's text was drawn last (the first frames of a video are made for it).
    pv_inner: Option<Rect>,
    /// The position in a multi-page file (a PDF page, a video step) the plugin is asked for; 0 = the first.
    plug_skip: u32,
    /// The plugin host the open plugin is asked through (Enter on a file); made at the first Enter.
    /// the shown directories, watched for changes made by other programs (config `watch`)
    watcher: Option<crate::watch::Watcher>,
    /// The file last asked of Neovim (asked once, painted later).
    pv_path_sent: Option<String>,
    pv_off: usize,
    /// The quick view of a folder is drawn as a panel is (its rows, columns and colours): the panel it is made into, kept by its key.
    pv_panel: Option<(String, Panel)>,
    /// Set while that panel is drawn: no prompt (the bar of the lines shown), no cursor, no info line.
    pseudo_view: bool,
    wake_tx: Sender<()>,
    wake_rx: Receiver<()>,
    /// Where each panel's rows are drawn (for the mouse): (x, y, w, h).
    list_rects: [Rect; 2],
    last_click: Option<(Instant, usize, usize)>,
    quit: bool,
    /// The output menu: what it chose to print (lvc ends and main prints it), and the choice it was opened on.
    print_out: Option<Vec<String>>,
    /// The user actions (config `[actions]` + plugins) and previewers.
    actions: Vec<crate::plugins::Action>,
    previewers: Vec<crate::plugins::Previewer>,
    /// Background actions finishing.
    act_tx: Sender<ActionDone>,
    act_rx: Receiver<ActionDone>,
    /// The sub-group of the open key group (`x a`: git files).
    sub: Option<char>,
    /// A line of the text on the screen to scroll to at the next draw (a hunk): the screen is in rows, a wrapped line is several.
    pv_line: Option<usize>,
    /// Where every button is: the app's, the plugins' (see keymap.rs).
    keymap: Keymap,
    /// What the git reads in the background found: (the directory, its work tree's state).
    /// The folders that are bookmarked (remote, path), for the mark in the type column; read again when the bookmarks file changes.
    bookmark_set: std::collections::HashSet<(Option<String>, String)>,
    bookmark_stamp: Option<std::time::SystemTime>,
    /// The columns the plugins bring (`[columns.<id>]`), asked for the names of each folder shown.
    columns: Vec<crate::plugins::ColumnDef>,
    /// A text on the whole screen (a diff, a commit): lines with their colour from the first character; shown by the viewer.
    view_text: Option<ViewText>,
    /// Previewer outputs by (previewer, path).
    pv_out: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>>,
    /// The query field has the keys (Ctrl-f / `/`); otherwise letters are commands (j / k ...).
    searching: bool,
    /// What Ctrl-z takes back, newest last (one entry per operation).
    undo: Vec<Vec<ops::Undo>>,
    /// what `R` does again: the last undone first
    redo: Vec<Vec<Redo>>,
    /// Directories visited, newest first (Alt-b).
    recent: Vec<PathBuf>,
    /// The plugin host: starts plugins on their first call, collects their answers (lvim-plugin).
    host: lvim_fuzzy_plugin::Host,
    /// The preview plugins (None = none installed), the request in flight and the answers so far, by file.
    plug: lvim_fuzzy_plugin::Previewer,
    /// Some plugin previews files (else the built-in providers show them, and the plugin host is asked nothing).
    plug_previews: bool,
    plug_wait: Option<(u64, PathBuf, u32)>,
    plug_answers: std::collections::HashMap<(PathBuf, u32), lvim_fuzzy_ui::provided::Answer>,
}

/// What the preview plugins made of a file (see `App::draw_plugin_preview`).
enum PluginShow {
    /// Drawn (or asked and waiting).
    Drawn,
    /// The plugin's configuration says Neovim shows this type.
    Nvim,
    /// ... the tool's own highlighter.
    Builtin,
    /// No plugin has a preview for it: the built-in providers go on.
    NotMine,
}

const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Config,
        look: Look,
        left: PathBuf,
        right: PathBuf,
        notes: Vec<String>,
        actions: Vec<crate::plugins::Action>,
        previewers: Vec<crate::plugins::Previewer>,
        plugin_defs: Vec<crate::plugins::Plugin>,
    ) -> App {
        let (wake_tx, wake_rx) = channel();
        let (act_tx, act_rx) = channel();
        let mut notes = notes;
        let mut host = lvim_fuzzy_plugin::Host::new(plugin_defs, wake_tx.clone());
        // every plugin's settings: its defaults, the shared file, then lvc's own [plugins.<name>]
        for e in host.configure_all(&crate::config::plugins_dir(), &cfg.plugins) {
            notes.push(e);
        }
        // ONE plugin host for the previews and the open decisions
        let plug = lvim_fuzzy_plugin::Previewer::load(&crate::config::plugin_roots(), "lvim-fuzzy-commander", &cfg.plugins, wake_tx.clone());
        let plug_previews = !plug.is_empty();
        let hidden = cfg.hidden;
        let mut app = App {
            loader: Loader::new(wake_tx.clone()),
            panels: [Panel::new(left, hidden), Panel::new(right, hidden)],
            _server: None,
            status: Default::default(),
            tabs: vec![None],
            tab_names: vec![None],
            saved_sig: String::new(),
            tab: 0,
            tab_btns: Default::default(),
            active: 0,
            // the quick view as it was left (remembered across runs)
            quick: crate::config::load_state().quick,
            cols: crate::config::load_state().cols,
            dir_counts: Default::default(),
            dialog: None,
            jobs: Vec::new(),
            next_job: 1,
            asks: Default::default(),
            toasts: Vec::new(),
            notes: Vec::new(),
            badges: Default::default(),
            help: false,
            help_sel: 0,
            help_off: 0,
            term_rows: 24,
            nvim: None,
            nvim_failed: cfg.preview != PreviewKind::Nvim,
            pv_path: None,
            drawer: lvim_fuzzy_ui::provided::Drawer::new(cfg.image_transfer_file),
            player: lvim_player::view::View::new(lvim_player::view::Settings {
                transfer_file: cfg.image_transfer_file,
                ..lvim_player::view::Settings::default()
            }),
            player_mode: false,
            pv_inner: None,
            plug_skip: 0,
            watcher: if cfg.watch { crate::watch::Watcher::new() } else { None },
            pv_path_sent: None,
            pv_off: 0,
            pv_panel: None,
            pseudo_view: false,
            wake_tx,
            wake_rx,
            list_rects: [Rect { x: 0, y: 0, w: 0, h: 0 }; 2],
            last_click: None,
            quit: false,
            print_out: None,
            actions,
            previewers,
            act_tx,
            act_rx,
            sub: None,
            pv_line: None,
            keymap: Keymap::default(),
            view_text: None,
            bookmark_set: Default::default(),
            bookmark_stamp: None,
            columns: Vec::new(),
            host,
            plug,
            plug_previews,
            plug_wait: None,
            plug_answers: Default::default(),
            pv_out: Default::default(),
            searching: false,
            chord: false,
            ctrl_c: false,
            fkeys: crate::config::FKEY_ACTIONS
                .iter()
                .map(|(a, def)| {
                    let canon = crate::plugins::KeySpec::parse(def).expect("default key");
                    let key = cfg.keys.iter().find(|(n, _)| n == a).map(|(_, k)| k.clone()).unwrap_or_else(|| canon.clone());
                    (*a, key, KeyEvent::new(canon.code, canon.mods))
                })
                .collect(),
            cmdkeys: crate::config::COMMANDS
                .iter()
                .map(|(n, def)| {
                    let canon = crate::plugins::KeySpec::parse(def).expect("default key");
                    let key = cfg.keys.iter().find(|(k, _)| k == n).map(|(_, k)| k.clone()).unwrap_or_else(|| canon.clone());
                    (*n, key, canon)
                })
                .collect(),
            synthetic: false,
            footer_focus: None,
            tab_focus: None,
            footer_btns: Vec::new(),
            footer_off: 0,
            footer_y: 0,
            chord_hints: cfg.key_hints,
            group: None,
            visual: None,
            chooser: None,
            keep_tabs: false,
            arc_enter: None,
            subshell: None,
            remote: None,
            remote_tasks: Default::default(),
            sync_browse: false,
            zoom: false,
            tip: false,
            name_x: std::cell::Cell::new(0),
            split: crate::config::load_state().split,
            split_x: 0,
            term_cols: 80,
            drag_split: false,
            split_dirty: None,
            state_dirty: None,
            viewer: false,
            fetch_jobs: Default::default(),
            fetching: Default::default(),
            fetch_failed: Default::default(),
            place_info: Default::default(),
            cache_memo: Default::default(),
            after_fetch: Vec::new(),
            shell_history: crate::config::load_shell_history(),
            hist_at: 0,
            comp: None,
            undo: Vec::new(),
            redo: Vec::new(),
            recent: Vec::new(),
            cfg,
            look,
        };
        if !notes.is_empty() {
            app.dialog = Some(Dialog::Message { title: "Config".into(), lines: notes });
        }
        app
    }

    fn p(&self) -> &Panel {
        &self.panels[self.active]
    }

    fn pm(&mut self) -> &mut Panel {
        &mut self.panels[self.active]
    }

    fn other(&self) -> &Panel {
        &self.panels[1 - self.active]
    }

    /// A short message of the app: an error is red, one that ends in `…` is a status (something is on its way), the rest are info.
    fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        let level = if error {
            5
        } else if text.ends_with('…') {
            2
        } else {
            1
        };
        self.notify_at(level, "", &text);
    }

    /// A notification by the name of its level (`debug` … `error`), from a plugin or the app.
    fn notify(&mut self, level: &str, who: &str, text: &str) {
        self.notify_at(level_of(level), who, text);
    }

    /// The values a setting steps through.
    fn settings_options(&self, d: &crate::config::Def) -> Vec<String> {
        use crate::config::Kind;
        let cur = self.cfg.get(d.id);
        let mut o: Vec<String> = match d.kind {
            Kind::Bool => vec!["off".into(), "on".into()],
            Kind::Choice(c) => c.iter().map(|s| s.to_string()).collect(),
            Kind::Editor => ["nvim", "vim", "nano", "micro", "hx", "emacs -nw", "code -w"]
                .iter()
                .filter(|e| lvim_fuzzy_plugin::have(e.split_whitespace().next().unwrap_or("")))
                .map(|s| s.to_string())
                .collect(),
            Kind::Theme => {
                let mut t: Vec<String> = std::fs::read_dir(crate::config::themes_dir())
                    .map(|d| d.filter_map(|e| e.ok()).filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned())).collect())
                    .unwrap_or_default();
                t.sort();
                t.dedup();
                t
            }
            Kind::Num { .. } => Vec::new(),
        };
        if !cur.is_empty() && !o.contains(&cur) {
            o.insert(0, cur);
        }
        o
    }

    /// A step of `by` in a setting of the settings panel: done at once where it can be, and kept.
    fn settings_change(&mut self, id: &str, by: isize) {
        use crate::config::Kind;
        let Some(d) = crate::config::DEFS.iter().find(|d| d.id == id) else { return };
        if self.cfg.fixed.iter().any(|f| f == d.key()) {
            self.toast(format!("{}: set in config.toml, change it there", d.label), false);
            return;
        }
        let cur = self.cfg.get(id);
        let new = match d.kind {
            Kind::Num { min, max, step } => (cur.parse::<i64>().unwrap_or(min) + by as i64 * step).clamp(min, max).to_string(),
            _ => {
                let o = self.settings_options(d);
                if o.is_empty() {
                    return;
                }
                let at = o.iter().position(|v| *v == cur).unwrap_or(0) as isize;
                o[(at + by).rem_euclid(o.len() as isize) as usize].clone()
            }
        };
        self.cfg.set(id, &new);
        match id {
            "key_hints" => self.chord_hints = self.cfg.key_hints,
            "hidden" => {
                let on = self.cfg.hidden;
                for p in &mut self.panels {
                    p.hidden = on;
                    p.reload();
                }
            }
            _ => {}
        }
        // the cards and the list follow the new limits at once
        let min = self.cfg.notify_min;
        self.toasts.retain(|t| t.level as usize >= min);
        while self.toasts.len() > self.cfg.notify_cards {
            self.toasts.remove(0);
        }
        while self.notes.len() > self.cfg.notify_history {
            self.notes.remove(0);
        }
        if let Err(e) = crate::config::save_settings(&self.cfg) {
            self.toast(e, true);
        }
    }

    fn notify_at(&mut self, level: u8, who: &str, text: &str) {
        let time: String = fsx::iso_now().chars().skip(11).take(8).collect();
        let t = Toast {
            level,
            title: who.to_string(),
            text: text.to_string(),
            time,
            until: Instant::now() + Duration::from_secs(self.cfg.notify_secs[level as usize]),
        };
        // the same thing said again replaces the card (a status becomes its result, a repeated one does not pile up)
        // a level the settings hide is not shown as a card, but the list (`oi`) keeps it
        if level as usize >= self.cfg.notify_min {
            self.toasts.retain(|x| !(x.title == t.title && (x.text == t.text || (x.level == 2 && level != 2))));
            self.toasts.push(t.clone());
            if self.toasts.len() > self.cfg.notify_cards {
                self.toasts.remove(0);
            }
        }
        if self.notes.len() >= self.cfg.notify_history {
            self.notes.remove(0);
        }
        self.notes.push(t);
    }

    /// Shift-Enter / `op`: leave printing the folder of the choice — the marked entries, or the one under the cursor (of a file: its folder), else
    /// the folder shown — so `cd "$(lvc)"` (or the shell function) goes there.
    fn cd_choice(&mut self) {
        if self.p().remote().is_some() {
            self.toast("cd prints a folder of this machine: not on a remote", false);
            return;
        }
        let base = self.p().dir().map(Path::to_path_buf).unwrap_or_else(fsx::home);
        let mut lines: Vec<String> = self.p().targets().iter().map(|p| p.to_string_lossy().into_owned()).collect();
        if lines.is_empty() {
            lines.push(base.to_string_lossy().into_owned());
        }
        self.print_out = Some(lines.iter().map(|l| lvim_fuzzy_ui::printas::folder(l, &base)).collect());
        self.quit = true;
    }

    /// `oo` → Notifications: what plugins told, the newest first.
    fn notifications(&mut self) {
        if self.notes.is_empty() {
            self.toast("no notifications yet", false);
            return;
        }
        let mut items = Vec::new();
        let mut cells = Vec::new();
        for n in self.notes.iter().rev() {
            let (name, _, glyph, colour) = LEVELS[n.level as usize];
            cells.push(vec![
                (n.time.clone(), "comment".into()),
                (format!("{glyph} {name}"), colour.into()),
                (n.title.clone(), "purple".into()),
                (n.text.clone(), String::new()),
            ]);
            items.push((format!("{} {name} {} {}", n.time, n.title, n.text), MenuItem::Note));
        }
        self.dialog = Some(Dialog::Pick { title: "Notifications".into(), items, cells, query: String::new(), sel: 0, typing: false });
    }

    /// The columns plugins bring: the plugins' functions are asked for the names of each folder shown (again when it is read again).
    pub fn set_columns(&mut self, cols: Vec<crate::plugins::ColumnDef>) {
        for c in &cols {
            // a column the state file does not know yet joins the list, on
            self.cols.ensure(&c.id, true, c.first);
        }
        self.columns = cols;
    }

    /// The columns, the path bar's pieces and the folder's state plugins bring all come from one call per column: each plugin function is asked
    /// for the folder shown in a panel (a folder of this machine, or of a server for a column that says `remote = true`), again when it is read again.
    fn columns_sync(&mut self) {
        if self.columns.is_empty() {
            return;
        }
        // the quick view's folder is asked too (the git marks and the rest of what the plugins' columns say)
        if let Some((_, p)) = self.pv_panel.as_mut()
            && let Some(key) = p.place_key()
        {
            if p.cells_dir.as_ref() != Some(&key) {
                p.cells_dir = Some(key.clone());
                p.cells_want = true;
            }
            if p.cells_want {
                p.cells_want = false;
                let names: Vec<String> = p.entries.iter().filter(|e| !e.is_parent()).map(|e| e.name.clone()).collect();
                let dirs: Vec<String> = p.entries.iter().filter(|e| !e.is_parent() && e.is_dir()).map(|e| e.name.clone()).collect();
                for c in self.columns.clone() {
                    if !self.cols.get(&c.id) && !c.always {
                        continue;
                    }
                    let ctx = serde_json::json!({"call": c.call, "column": c.id, "dir": key.1, "remote": key.0, "ssh": serde_json::Value::Null, "names": names, "dirs": dirs});
                    if let Err(e) = self.host.call(&c.plugin, &c.call, ctx, std::slice::from_ref(&key.1)) {
                        self.toast(e, true);
                    }
                }
            }
        }
        for i in 0..2 {
            let Some(key) = self.panels[i].place_key() else { continue };
            // a server's folder: only once it is listed (the connection is made, the key is in the agent), and never asking for a secret
            if key.0.is_some() && (self.panels[i].loading || self.panels[i].error.is_some()) {
                continue;
            }
            if self.panels[i].cells_dir.as_ref() != Some(&key) {
                self.panels[i].cells_dir = Some(key.clone());
                self.panels[i].cells_want = true;
            }
            if !self.panels[i].cells_want {
                continue;
            }
            self.panels[i].cells_want = false;
            let names: Vec<String> = self.panels[i].entries.iter().filter(|e| !e.is_parent()).map(|e| e.name.clone()).collect();
            let dirs: Vec<String> = self.panels[i].entries.iter().filter(|e| !e.is_parent() && e.is_dir()).map(|e| e.name.clone()).collect();
            let ssh = key.0.as_deref().and_then(|r| self.ssh_of(r));
            for c in self.columns.clone() {
                if !self.cols.get(&c.id) && !c.always {
                    continue;
                }
                if key.0.is_some() && (!c.remote || ssh.is_none()) {
                    continue;
                }
                let ctx = serde_json::json!({"call": c.call, "column": c.id, "dir": key.1, "remote": key.0, "ssh": ssh, "names": names, "dirs": dirs});
                if let Err(e) = self.host.call(&c.plugin, &c.call, ctx, std::slice::from_ref(&key.1)) {
                    self.toast(e, true);
                }
            }
        }
    }

    /// Ask the plugins again about every folder shown (after an operation, or at the user's wish).
    fn columns_refresh(&mut self) {
        for p in self.panels.iter_mut().chain(self.tabs.iter_mut().flatten().flat_map(|t| t.panels.iter_mut())) {
            p.cells_want = true;
        }
    }

    /// The label of a column in the columns list: a built-in one, or the title a plugin gave its column.
    fn col_label(&self, key: &str) -> String {
        crate::config::Cols::label(key)
            .map(str::to_string)
            .or_else(|| self.columns.iter().find(|c| c.id == key).map(|c| format!("{} (plugin {})", c.title, c.plugin)))
            .unwrap_or_else(|| key.to_string())
    }

    // ── the loop ────────────────────────────────────────────────────────────────────────────────────

    pub fn run(mut self, term: &mut Term) -> std::io::Result<Outcome> {
        // listen for the other instances: their lines arrive as a control action's
        let (tx, wake) = (self.act_tx.clone(), self.wake_tx.clone());
        self._server = crate::instances::serve(self.status.clone(), move |lines| {
            let _ = tx.send(ActionDone { title: "lvim-fuzzy-commander".into(), lines, control: true, reload: false, ok: true, err: String::new() });
            let _ = wake.send(());
        });
        // keys and background work arrive on one channel: the loop sleeps until either, and wakes at once
        let ev_rx = lvim_fuzzy_ui::input::spawn(self.wake_tx.clone());
        lvim_fuzzy_ui::termguard::watch(self.wake_tx.clone());
        if let Some(w) = &self.watcher {
            w.notify_on(self.wake_tx.clone());
        }
        // the directories watched from the start, not after the first wait
        self.pump_watch();
        // the screen is drawn when something happened (a key, a wake-up, a deadline), not on a timer
        let mut redraw = true;
        loop {
            // a signal (TERM, HUP, INT, QUIT): leave by the normal way — the state is saved, the processes stopped, the socket and the
            // terminal given back as the loop ends and the app and the terminal are dropped
            if lvim_fuzzy_ui::termguard::pending_signal().is_some() {
                self.quit = true;
            }
            {
                let dir = |p: &Panel| p.dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
                *self.status.lock().unwrap() = format!("{}\t{}\t{}\t{}", std::process::id(), dir(&self.panels[0]), dir(&self.panels[1]), self.active);
            }
            self.pump_job();
            self.remote_sync();
            self.pump_remote();
            self.columns_sync();
            // (what changes on disk with no wake-up of its own is looked at on every turn of the loop, the half-second one too)
            redraw |= self.bookmarks_sync();
            if !self.after_fetch.is_empty() {
                self.run_after_fetch(term)?;
            }
            if redraw {
                let cv = self.draw(term.w, term.h);
                term.draw(cv)?;
                redraw = false;
            }
            if self.quit {
                // the way it is left is the way it opens next time
                self.save_state();
                break;
            }
            self.save_state_if_changed();
            if self.split_dirty.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
                self.split_dirty = None;
                self.save_state();
            }
            // sleep until a key or a wake-up (a preview made, an archive listed, Neovim painted, a change
            // on disk, an action done): both come on the wake channel, so nothing waits for a tick. The
            // timeouts are only for what has no wake-up of its own: the 30 ms before a picture goes out,
            // a job's progress, a message's expiry.
            let now = Instant::now();
            // the nearest deadline of something that has no wake-up of its own; none: the wait is only a safety net and ends with no redraw
            let mut deadline: Option<Duration> = None;
            let mut sooner = |d: Duration| deadline = Some(deadline.map_or(d, |x| x.min(d)));
            if self.drawer.take_wait() {
                sooner(Duration::from_millis(10));
            }
            if !self.jobs.is_empty() {
                sooner(Duration::from_millis(80));
            }
            if let Some(t) = self.toasts.iter().map(|t| t.until).min() {
                sooner(t.saturating_duration_since(now).max(Duration::from_millis(1)));
            }
            if let Some(t) = self.state_dirty {
                sooner(STATE_SAVE_DELAY.saturating_sub(t.elapsed()).max(Duration::from_millis(1)));
            }
            if let Some(t) = self.split_dirty {
                sooner(Duration::from_millis(1500).saturating_sub(t.elapsed()).max(Duration::from_millis(1)));
            }
            // the player: its frames and its bar go out as bytes at its pace, the screen is drawn again only when its text
            // changed (the time, the state)
            let player_in = self.player.wake_in();
            let timeout = match (deadline, player_in) {
                (Some(a), Some(b)) => a.min(b),
                (a, b) => a.or(b).unwrap_or(Duration::from_millis(500)),
            };
            let woken = self.wake_rx.recv_timeout(timeout).is_ok();
            while self.wake_rx.try_recv().is_ok() {}
            redraw |= woken || deadline.is_some_and(|d| d <= timeout);
            if player_in.is_some() {
                let t = self.player.tick();
                if !t.raw.is_empty() {
                    term.write_raw(&t.raw)?;
                }
                redraw |= t.redraw;
            }
            while let Ok(ev) = ev_rx.try_recv() {
                self.handle(ev, term)?;
                redraw = true;
            }
            self.pump_watch();
            while let Ok(done) = self.act_rx.try_recv() {
                self.action_done(done);
            }
            self.pump_procs();
            self.note_recent();
            if self.player.path().is_some() {
                let before = self.player.path().map(Path::to_path_buf);
                self.player_follow();
                redraw |= self.player.path().map(Path::to_path_buf) != before;
            }
            let now = Instant::now();
            let before = self.toasts.len();
            self.toasts.retain(|t| now <= t.until);
            redraw |= self.toasts.len() != before;
        }
        if let Some(n) = self.nvim.take() {
            n.quit();
        }
        self.stop_procs();
        Ok(Outcome { dir: self.p().dir().map(Path::to_path_buf), cd_on_quit: self.cfg.cd_on_quit, print: self.print_out.take().unwrap_or_default() })
    }

    /// What other programs changed: watch the directories shown now (the panels', the quick view's, the
    /// trash's for its view) and reload a panel whose directory changed. A panel whose directory is gone
    /// goes to the nearest one that still exists.
    fn pump_watch(&mut self) {
        if self.watcher.is_none() {
            return;
        }
        let mut dirs: Vec<PathBuf> = Vec::new();
        for p in &self.panels {
            match p.dir() {
                Some(d) => dirs.push(d.to_path_buf()),
                None if p.is_trash() => {
                    // each trash's info/ changes with every item trashed, restored or purged
                    for (t, _) in crate::trash::trash_dirs() {
                        dirs.push(t.join("info"));
                    }
                }
                None => {}
            }
        }
        if self.quick
            && let Some(cur) = self.p().current_path()
            && cur.is_dir()
        {
            dirs.push(cur);
        }
        dirs.sort();
        dirs.dedup();
        let Some(w) = self.watcher.as_mut() else {
            return;
        };
        let changed = w.changed();
        w.set(&dirs);
        if changed.is_empty() {
            return;
        }
        for p in &mut self.panels {
            let hit = match p.dir() {
                Some(d) => changed.iter().any(|c| c == d),
                None => p.is_trash(),
            };
            if !hit {
                continue;
            }
            if let Some(d) = p.dir().map(Path::to_path_buf)
                && !d.is_dir()
            {
                let mut up = d.as_path();
                while let Some(parent) = up.parent() {
                    up = parent;
                    if up.is_dir() {
                        break;
                    }
                }
                p.go(Place::Dir(up.to_path_buf()));
            } else {
                p.reload();
            }
        }
    }

    /// Remember the panels' directories (newest first, at most 30) for Alt-b.
    fn note_recent(&mut self) {
        for i in 0..2 {
            if let Some(d) = self.panels[i].dir().map(Path::to_path_buf)
                && self.recent.first() != Some(&d)
            {
                self.recent.retain(|p| p != &d);
                self.recent.insert(0, d);
                self.recent.truncate(30);
            }
        }
    }

    fn handle(&mut self, ev: Event, term: &mut Term) -> std::io::Result<()> {
        match ev {
            Event::Resize(w, h) => {
                term.resize(w, h);
                // a font change resizes the cells: the images are drawn again at the new size
                lvim_fuzzy_ui::iconimg::resized();
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                // LVC_KEYLOG=FILE: every key as it arrives (for finding out why a key does nothing)
                if let Ok(path) = std::env::var("LVC_KEYLOG")
                    && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
                {
                    use std::io::Write;
                    let _ = writeln!(f, "{:?} {:?}", k.code, k.modifiers);
                }
                self.key(k, term)?;
            }
            Event::Mouse(m) => self.mouse(m, term)?,
            _ => {}
        }
        Ok(())
    }

    // ── jobs ────────────────────────────────────────────────────────────────────────────────────────

    fn key(&mut self, k: KeyEvent, term: &mut Term) -> std::io::Result<()> {
        // Esc ends visual mode, the marks stay
        if self.visual.is_some() && k.code == KeyCode::Esc && self.dialog.is_none() && self.group.is_none() {
            self.visual = None;
            return Ok(());
        }
        // Ctrl-i (a terminal with the keyboard protocol tells it from Tab): the whole name under the cursor; any other key hides it
        if self.tip || (k.code == KeyCode::Char('i') && k.modifiers.contains(KeyModifiers::CONTROL)) {
            let open = k.code == KeyCode::Char('i') && k.modifiers.contains(KeyModifiers::CONTROL) && self.dialog.is_none() && self.group.is_none();
            let was = self.tip;
            self.tip = open && !was;
            if open || k.code == KeyCode::Esc {
                return Ok(());
            }
        }
        let before = (self.tab, self.active, self.panels[self.active].place.clone());
        let r = self.key_inner(k, term);
        // what a panel refused to do (a remote does not let go of the panel but by a disconnect)
        let said: Vec<String> = self.panels.iter_mut().filter_map(|p| p.notice.take()).collect();
        if let Some(n) = said.into_iter().next() {
            self.toast(n, false);
        }
        self.visual_update();
        if self.sync_browse && before.0 == self.tab && before.1 == self.active {
            self.sync_other_panel(&before.2);
        }
        r
    }

    /// How many pages / points the file in the viewer has (1: none to move among).
    /// The viewer shows a sound or a video (not a text).
    fn viewer_media(&self) -> bool {
        let Some(path) = self.p().current_path().or_else(|| self.viewer_cache()) else { return false };
        matches!(lvim_fuzzy_ui::media::kind_of(&path), Some(lvim_fuzzy_ui::media::Kind::Audio | lvim_fuzzy_ui::media::Kind::Video))
    }

    fn viewer_positions(&self) -> u32 {
        if self.view_text.is_some() {
            return 1;
        }
        let Some(path) = self.p().current_path().or_else(|| self.viewer_cache()) else { return 1 };
        match self.plug_answers.get(&(path, self.plug_skip)) {
            Some(lvim_fuzzy_ui::provided::Answer::Preview(p)) => p.positions,
            _ => 1,
        }
    }

    /// The cached copy of the remote file under the cursor, when it is there.
    fn viewer_cache(&self) -> Option<PathBuf> {
        let (remote, _) = self.p().remote()?;
        let e = self.p().current().cloned().filter(|e| !e.is_parent() && !e.is_dir())?;
        let rpath = self.p().remote_path_of(&e)?;
        self.cache_memo.borrow().get(&(remote.to_string(), rpath, e.size, e.mtime)).cloned()
    }

    /// The top / the end of what the viewer shows: a Neovim preview gets `gg` / `G`, the built-in one moves its offset.
    fn preview_edge(&mut self, top: bool) {
        if self.view_text.is_some() {
            self.pv_off = if top { 0 } else { usize::MAX / 2 };
            return;
        }
        let cur = self.pcur().map(|p| p.to_string_lossy().into_owned());
        if let Some(nv) = &self.nvim {
            let shown = nv.grid.lock().unwrap().shown.clone();
            if shown.is_some() && shown == cur && cur.as_deref().is_some_and(|c| Path::new(c).is_file()) {
                nv.input(if top { "gg" } else { "G" });
                return;
            }
        }
        self.pv_off = if top { 0 } else { 1_000_000 };
    }

    /// The viewer (vf): j / k / ↑ ↓ a line, Ctrl-d / Ctrl-u / Space / PgDn / PgUp a page, J / K the pages of a document or the points of a
    /// video, g / G the top / the end, Esc / q / Enter / vf close.
    fn viewer_key(&mut self, k: KeyEvent) -> std::io::Result<()> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // a diff on the screen has keys of its own: the hunks
        if !ctrl && self.view_text.is_some() {
            let c = match k.code {
                KeyCode::Char(c) => Some(c),
                KeyCode::Tab => Some('\t'),
                _ => None,
            };
            if let Some(c) = c
                && self.text_key(c)
            {
                return Ok(());
            }
        }
        // a sound or a video: the player's keys, not the text's (p / Space plays it)
        if !ctrl && self.view_text.is_none() && self.viewer_media() {
            let playing = self.player.path().is_some() && self.player.path() == self.p().current_path().as_deref();
            match lvim_player::view::act_for(&k) {
                Some(a) if playing => {
                    self.player.act(a);
                    return Ok(());
                }
                Some(lvim_player::view::Act::Toggle) => {
                    self.play_current();
                    // the viewer has the keys; the panels' player mode is not wanted under it
                    self.player_mode = false;
                    return Ok(());
                }
                // the text's keys mean nothing here
                Some(_) => return Ok(()),
                None => {}
            }
        }
        match k.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') | KeyCode::Char('f') | KeyCode::Char('V') if !ctrl => self.close_viewer(),
            // up onto the tab bar, down onto the button bar, as everywhere
            KeyCode::Char('k') if ctrl && self.tabs.len() > 1 => self.tab_focus = Some(self.tab),
            KeyCode::Char('j') if ctrl => self.footer_focus = Some(0),
            KeyCode::Char('b') if !ctrl => self.scroll_preview(-2, true),
            KeyCode::Char('j') | KeyCode::Down if !ctrl => self.scroll_preview(1, false),
            KeyCode::Char('k') | KeyCode::Up if !ctrl => self.scroll_preview(-1, false),
            KeyCode::Char('e') if ctrl => self.scroll_preview(1, false),
            KeyCode::Char('y') if ctrl => self.scroll_preview(-1, false),
            KeyCode::Char('d') if ctrl => self.scroll_preview(1, true),
            KeyCode::Char('u') if ctrl => self.scroll_preview(-1, true),
            KeyCode::Char(' ') | KeyCode::PageDown => self.scroll_preview(2, true),
            KeyCode::PageUp => self.scroll_preview(-2, true),
            KeyCode::Char('J') => {
                if !self.seek(1) {
                    self.scroll_preview(3, false);
                }
            }
            KeyCode::Char('K') => {
                if !self.seek(-1) {
                    self.scroll_preview(-3, false);
                }
            }
            KeyCode::Char('g') | KeyCode::Home => self.preview_edge(true),
            KeyCode::Char('G') | KeyCode::End => self.preview_edge(false),
            _ => {}
        }
        Ok(())
    }

    /// Synchronized browsing: the active panel went from `old` into a directory or out of one: the other panel does the same
    /// when it can (a directory of that name is there to go into; the same kind of place).
    fn sync_other_panel(&mut self, old: &Place) {
        let now = self.panels[self.active].place.clone();
        if now == *old {
            return;
        }
        let o = 1 - self.active;
        enum Move {
            Down(String),
            Up,
        }
        let step = match (old, &now) {
            (Place::Dir(a), Place::Dir(b)) if b.parent() == Some(a.as_path()) => b.file_name().map(|n| Move::Down(n.to_string_lossy().into_owned())),
            (Place::Dir(a), Place::Dir(b)) if a.parent() == Some(b.as_path()) => Some(Move::Up),
            (Place::Remote { remote: r1, path: a }, Place::Remote { remote: r2, path: b }) if r1 == r2 => {
                let norm = |p: &str| p.trim_end_matches('/').to_string();
                let parent_of = |p: &str| crate::panel::remote_parent(p).map(|x| norm(&x));
                if parent_of(b) == Some(norm(a)) {
                    Some(Move::Down(norm(b).rsplit('/').next().unwrap_or("").to_string()))
                } else if parent_of(a) == Some(norm(b)) {
                    Some(Move::Up)
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some(step) = step else { return };
        match step {
            Move::Up => self.panels[o].up(),
            Move::Down(name) => {
                let target = match &self.panels[o].place {
                    Place::Dir(d) if d.join(&name).is_dir() => Some(Place::Dir(d.join(&name))),
                    Place::Remote { remote, path } if self.panels[o].entries.iter().any(|e| e.name == name && e.is_dir()) => {
                        Some(Place::Remote { remote: remote.clone(), path: crate::panel::remote_join(path, &name) })
                    }
                    _ => None,
                };
                if let Some(t) = target {
                    self.panels[o].go(t);
                }
            }
        }
    }

    /// `os` / `gi`: the other panel goes where this one is — a directory of this machine, a directory of a remote (the same
    /// connection, the same path), or what this panel was entered from when it shows an archive.
    fn same_place(&mut self) {
        let o = 1 - self.active;
        let p = self.p();
        let target = match &p.archive {
            Some(a) => a.origin.clone().or_else(|| a.archive.parent().map(|d| Place::Dir(d.to_path_buf()))),
            None => Some(p.place.clone()),
        };
        let Some(target) = target else { return };
        if self.panels[o].place == target {
            self.toast("the other panel is here already", false);
            return;
        }
        // from a remote only to a remote (a refusal is said by the panel)
        self.panels[o].go(target);
    }

    /// `V`: start visual mode on the cursor's row, or end it (the marks stay).
    fn toggle_visual(&mut self) {
        if self.visual.take().is_some() {
            return;
        }
        let (tab, panel) = (self.tab, self.active);
        let p = self.p();
        self.visual = Some(Visual { tab, panel, anchor: p.cursor, base: p.marked.clone() });
        self.visual_update();
    }

    /// In visual mode the marks are the ones from before plus the rows between the start and the cursor.
    fn visual_update(&mut self) {
        let Some(v) = &self.visual else { return };
        if v.tab != self.tab || v.panel != self.active {
            self.visual = None;
            return;
        }
        let (lo, hi) = (v.anchor.min(self.panels[v.panel].cursor), v.anchor.max(self.panels[v.panel].cursor));
        let mut marks = v.base.clone();
        let p = &self.panels[v.panel];
        for &i in p.shown.iter().skip(lo).take(hi + 1 - lo) {
            let e = &p.entries[i];
            if !e.is_parent() {
                marks.insert(e.name.clone());
            }
        }
        self.panels[v.panel].marked = marks;
    }

    /// Everything lvc remembers between runs: the quick view, the columns, and the tabs as they are — their order and
    /// names, both directories of each with the entry under the cursor, the active panel, the quick view.
    fn state(&self) -> crate::config::State {
        use crate::config::{PanelSave, TabSave};
        let panel = |p: &Panel| PanelSave {
            // a panel in the trash keeps the directory it came from (home when it has none)
            dir: p
                .archive
                .as_ref()
                .and_then(|a| a.archive.parent().map(Path::to_path_buf))
                .or_else(|| p.dir().map(Path::to_path_buf))
                .or_else(|| p.last_dir())
                .unwrap_or_else(fsx::home),
            cursor: p.current().map(|e| e.name.clone()).filter(|n| n != "..").unwrap_or_default(),
            trash: p.is_trash(),
            hidden: Some(p.hidden),
        };
        let tabs = (0..self.tabs.len())
            .map(|i| {
                let (panels, active, quick) = match &self.tabs[i] {
                    Some(t) => (&t.panels, t.active, t.quick),
                    None => (&self.panels, self.active, self.quick),
                };
                TabSave { name: self.tab_names[i].clone(), panels: [panel(&panels[0]), panel(&panels[1])], active, quick }
            })
            .collect();
        crate::config::State { quick: self.quick, cols: self.cols.clone(), tabs, tab: self.tab, split: self.split }
    }

    fn save_state(&mut self) {
        // a chooser run is a visit, not the way lvc was left (unless the host asked to keep the tabs)
        if self.chooser.is_some() && !self.keep_tabs {
            return;
        }
        let st = self.state();
        self.saved_sig = Self::sig(&st);
        crate::config::save_state(&st);
    }

    /// What decides whether the state is saved again: everything but the cursors (those are written with the rest).
    fn sig(st: &crate::config::State) -> String {
        let mut s = format!("{}|{}|{:?}", st.quick, st.tab, st.cols);
        for t in &st.tabs {
            s += &format!(
                "|{:?}/{}{}{:?}/{}{}{:?}/{}/{}",
                t.name,
                t.panels[0].dir.display(),
                t.panels[0].trash,
                t.panels[0].hidden,
                t.panels[1].dir.display(),
                t.panels[1].trash,
                t.panels[1].hidden,
                t.active,
                t.quick
            );
        }
        s
    }

    /// Save when the tabs, a directory or the current tab changed since the last save — but at most once in a while:
    /// every save is a file written and renamed over, and going through directories fast must not be a
    /// burst of them (a file-deletion monitor counts each rename as a delete). Leaving saves at once.
    fn save_state_if_changed(&mut self) {
        if Self::sig(&self.state()) == self.saved_sig {
            self.state_dirty = None;
        } else if self.state_dirty.is_none() {
            self.state_dirty = Some(Instant::now());
        } else if self.state_dirty.is_some_and(|t| t.elapsed() >= STATE_SAVE_DELAY) {
            self.state_dirty = None;
            self.save_state();
        }
    }

    /// Open the tabs as they were left (started with no directory given): each with its two directories and the
    /// entry the cursor was on, its name, its quick view, the active panel; the tab that was current is current.
    pub fn restore_tabs(&mut self, saved: &crate::config::State) {
        if saved.tabs.is_empty() {
            return;
        }
        let hidden = self.p().hidden;
        let make = |ps: &crate::config::PanelSave| {
            let dir = if ps.dir.is_dir() { ps.dir.clone() } else { fsx::home() };
            let mut p = Panel::new(dir, ps.hidden.unwrap_or(hidden));
            if ps.trash {
                p.go(Place::Trash);
            }
            if !ps.cursor.is_empty() {
                p.select_name(&ps.cursor);
            }
            p
        };
        let current = saved.tab.min(saved.tabs.len() - 1);
        let (mut slots, mut names) = (Vec::new(), Vec::new());
        for (i, t) in saved.tabs.iter().enumerate() {
            let panels = [make(&t.panels[0]), make(&t.panels[1])];
            names.push(t.name.clone());
            if i == current {
                self.panels = panels;
                self.active = t.active;
                self.quick = t.quick;
                slots.push(None);
            } else {
                slots.push(Some(TabState { panels, active: t.active, quick: t.quick, zoom: false, viewer: false }));
            }
        }
        self.tabs = slots;
        self.tab_names = names;
        self.tab = current;
    }

    /// `yy` / `yx`: the marked items (or the one under the cursor) into the buffer, copied or cut; the marks go.
    fn yank(&mut self, cut: bool) {
        if self.p().is_trash() {
            return;
        }
        // on a remote the buffer holds paths IN it (and which are directories)
        if let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            let items = self.remote_items();
            if items.is_empty() {
                return;
            }
            let n = items.len();
            let (paths, dirs): (Vec<PathBuf>, Vec<bool>) = items.into_iter().map(|(p, d)| (PathBuf::from(p), d)).unzip();
            crate::config::save_buffer(&crate::config::Buffer { cut, paths, remote: Some(remote), dirs });
            self.pm().marked.clear();
            self.toast(format!("{n} on the remote in the buffer, to {} (pp pastes them)", if cut { "move" } else { "copy" }), false);
            return;
        }
        let paths = self.p().targets();
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        // the files themselves go to the desktop clipboard too: other programs paste them
        if self.cfg.clipboard_files {
            clipboard_files(&paths);
        }
        crate::config::save_buffer(&crate::config::Buffer { cut, paths, remote: None, dirs: Vec::new() });
        self.pm().marked.clear();
        self.toast(format!("{n} in the buffer, to {}", if cut { "move (pp pastes them)" } else { "copy (pp pastes them)" }), false);
    }

    /// The marked remote entries of the active panel (or the one under the cursor): (path in the remote, is a directory).
    fn remote_items(&self) -> Vec<(String, bool)> {
        let p = self.p();
        let names: Vec<String> = if p.marked.is_empty() {
            p.current().filter(|e| !e.is_parent()).map(|e| e.name.clone()).into_iter().collect()
        } else {
            p.marked.iter().cloned().collect()
        };
        p.entries.iter().filter(|e| names.contains(&e.name)).filter_map(|e| p.remote_path_of(e).map(|rp| (rp, e.is_dir()))).collect()
    }

    /// The buffer and the directory a paste goes to (`other`: the other panel's), or why not.
    fn paste_target(&mut self, other: bool) -> Option<(crate::config::Buffer, PathBuf)> {
        let buf = crate::config::load_buffer();
        if buf.paths.is_empty() {
            self.toast("the buffer is empty (yy copies, yx cuts)", true);
            return None;
        }
        if buf.remote.is_some() {
            self.toast("the buffer holds files of a remote: this paste works on files of this machine (pp, po and pc do both)", true);
            return None;
        }
        let panel = if other { self.other() } else { self.p() };
        match panel.dir() {
            Some(d) => Some((buf, d.to_path_buf())),
            None => {
                self.toast("not into the trash", true);
                None
            }
        }
    }

    /// `pp` / `po` / `pc`: the buffer into this (or the other) panel's directory — a local one, or a remote one: between this machine
    /// and a remote the files go through the plugin (`get` / `put`); a cut buffer moves and is emptied, `as_copy` copies it whatever it
    /// holds (and keeps it). Remote to another remote has no relay yet (a cut inside one remote is a rename).
    fn paste(&mut self, other: bool, as_copy: bool) {
        let buf = crate::config::load_buffer();
        if buf.paths.is_empty() {
            self.toast("the buffer is empty (yy copies, yx cuts)", true);
            return;
        }
        let place = if other { self.other().place.clone() } else { self.p().place.clone() };
        let mv = buf.cut && !as_copy;
        let kind = if mv { JobKind::Move } else { JobKind::Copy };
        let label = if buf.paths.len() == 1 {
            buf.paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            format!("{} items", buf.paths.len())
        };
        let started = match (&buf.remote, place) {
            (_, Place::Trash) => {
                self.toast("not into the trash", true);
                return;
            }
            // local files into a local directory: as always
            (None, Place::Dir(dir)) => {
                self.start_job(kind, buf.paths.clone(), Some(dir));
                true
            }
            // local files up to a remote directory
            (None, Place::Remote { remote, path }) => {
                let steps: Vec<Vec<String>> = buf
                    .paths
                    .iter()
                    .map(|s| {
                        let name = s.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        vec!["put".to_string(), remote.clone(), crate::panel::remote_join(&path, &name), s.to_string_lossy().into_owned()]
                    })
                    .collect();
                let then = mv.then(|| {
                    format!("rm -rf -- {}", buf.paths.iter().map(|s| lvim_fuzzy_plugin::types::quote(&s.to_string_lossy())).collect::<Vec<_>>().join(" "))
                });
                self.remote_job(kind, label, steps, then).is_some()
            }
            // remote files down into a local directory
            (Some(remote), Place::Dir(dir)) => {
                let mut steps: Vec<Vec<String>> = Vec::new();
                for (i, p) in buf.paths.iter().enumerate() {
                    let rp = p.to_string_lossy().into_owned();
                    let name = rp.trim_end_matches('/').rsplit('/').next().unwrap_or("x").to_string();
                    steps.push(vec!["get".into(), remote.clone(), rp.clone(), dir.join(&name).to_string_lossy().into_owned()]);
                    if mv {
                        let mut rm = vec!["rm".into(), remote.clone(), rp];
                        if buf.dirs.get(i).copied().unwrap_or(false) {
                            rm.push("dir".into());
                        }
                        steps.push(rm);
                    }
                }
                self.remote_job(kind, label, steps, None).is_some()
            }
            // inside one remote: a cut is a rename into the directory
            (Some(r1), Place::Remote { remote: r2, path }) if *r1 == r2 && mv => {
                let steps: Vec<Vec<String>> = buf
                    .paths
                    .iter()
                    .map(|p| {
                        let rp = p.to_string_lossy().into_owned();
                        let name = rp.trim_end_matches('/').rsplit('/').next().unwrap_or("x").to_string();
                        vec!["mv".to_string(), r1.clone(), rp, crate::panel::remote_join(&path, &name)]
                    })
                    .collect();
                self.remote_job(kind, label, steps, None).is_some()
            }
            // to another remote (or a copy inside one): through a temporary copy on this machine
            (Some(r1), Place::Remote { remote: r2, path }) => {
                let items: Vec<(String, bool)> =
                    buf.paths.iter().enumerate().map(|(i, p)| (p.to_string_lossy().into_owned(), buf.dirs.get(i).copied().unwrap_or(false))).collect();
                self.relay_remote(r1, &items, &r2, &path, mv);
                true
            }
        };
        if mv && started {
            crate::config::save_buffer(&crate::config::Buffer::default());
        }
    }

    /// `pr`: the paste's target as a field (a rename mask may end it), as for F5 / F3.
    fn paste_rename(&mut self) {
        let Some((buf, dir)) = self.paste_target(false) else { return };
        let what = if buf.paths.len() == 1 {
            buf.paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            format!("{} items", buf.paths.len())
        };
        let title = format!("Paste {what} to");
        self.input(&title, &fsx::tilde(&dir), InputAction::PasteTo(buf.paths, buf.cut));
    }

    /// `pl`: symbolic links to the buffer's items in this directory (the links dialog: Tab toggles relative).
    fn paste_links(&mut self) {
        let Some((buf, dir)) = self.paste_target(false) else { return };
        let name = if buf.paths.len() == 1 { buf.paths[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { String::new() };
        let title = symlink_title(buf.paths.len(), false);
        self.input(&title, &name, InputAction::Symlink { targets: buf.paths, dir, relative: false });
    }

    /// `ph`: hard links to the buffer's files in this directory (a directory cannot be hard-linked).
    fn paste_hard(&mut self) {
        let Some((buf, dir)) = self.paste_target(false) else { return };
        let (mut done, mut errs) = (0, Vec::new());
        for p in &buf.paths {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            match std::fs::hard_link(p, dir.join(&name)) {
                Ok(()) => done += 1,
                Err(e) => errs.push(format!("{name}: {e}")),
            }
        }
        for p in &mut self.panels {
            p.reload();
        }
        if errs.is_empty() {
            self.toast(format!("{done} hard link(s) made"), false);
        } else {
            self.dialog = Some(Dialog::Message { title: format!("hard links: {done} made, {} failed", errs.len()), lines: errs });
        }
    }

    /// `pm`: the paths in the system clipboard (one a line, or file:// URIs) copied into this directory.
    fn paste_clipboard(&mut self) {
        if self.p().is_trash() {
            return;
        }
        let Some(dir) = self.p().dir().map(Path::to_path_buf) else { return };
        let cmd: Option<(&str, &[&str])> = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            Some(("wl-paste", &["-n"]))
        } else if std::env::var_os("DISPLAY").is_some() {
            Some(("xclip", &["-selection", "clipboard", "-o"]))
        } else {
            None
        };
        let Some((prog, args)) = cmd else {
            self.toast("no clipboard tool (wl-paste / xclip) for this session", true);
            return;
        };
        // files copied in another program are offered as `text/uri-list`: asked for first; else the text that is there
        let uri_args: Vec<&str> =
            if prog == "wl-paste" { vec!["-n", "--type", "text/uri-list"] } else { vec!["-selection", "clipboard", "-t", "text/uri-list", "-o"] };
        let text = std::process::Command::new(prog)
            .args(&uri_args)
            .output()
            .ok()
            .filter(|o| o.status.success() && !o.stdout.is_empty())
            .or_else(|| std::process::Command::new(prog).args(args).output().ok().filter(|o| o.status.success()));
        let paths: Vec<PathBuf> = text
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
            .lines()
            // `file:///a%20b` is `/a b`; a line of a file manager's own (`copy`, `cut`) is no path
            .map(|l| match l.trim().strip_prefix("file://") {
                Some(u) => uri_decode(u),
                None => l.trim().to_string(),
            })
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.symlink_metadata().is_ok())
            .collect();
        if paths.is_empty() {
            self.toast("no existing paths in the clipboard", true);
            return;
        }
        self.start_job(JobKind::Copy, paths, Some(dir));
    }

    /// `pv`: what is waiting in the buffer.
    fn buffer_view(&mut self) {
        let buf = crate::config::load_buffer();
        if buf.paths.is_empty() {
            self.toast("the buffer is empty (yy copies, yx cuts)", false);
            return;
        }
        let title = format!(
            "Buffer: {} item(s) to {}{}",
            buf.paths.len(),
            if buf.cut { "move" } else { "copy" },
            buf.remote.as_ref().map(|r| format!(" — on {r}")).unwrap_or_default()
        );
        let lines = buf.paths.iter().map(|p| if buf.remote.is_some() { p.to_string_lossy().into_owned() } else { fsx::tilde(p) }).collect();
        self.dialog = Some(Dialog::Message { title, lines });
    }

    /// `vd`: compare the two panels' directories by name, size and time: in each panel the entries that the other
    /// has not, or has different (a file's size or modification time), are marked — copy them with `oc`.
    fn compare_panels(&mut self) {
        use std::collections::HashMap;
        if self.panels.iter().any(Panel::is_trash) {
            self.toast("not in the trash", true);
            return;
        }
        let facts = |p: &Panel| -> HashMap<String, (bool, u64, i64)> {
            p.entries.iter().filter(|e| !e.is_parent()).map(|e| (e.name.clone(), (e.is_dir(), e.size, e.mtime))).collect()
        };
        let (a, b) = (facts(&self.panels[0]), facts(&self.panels[1]));
        let differs = |x: &(bool, u64, i64), y: Option<&(bool, u64, i64)>| match y {
            None => true,
            Some(y) => x.0 != y.0 || (!x.0 && (x.1 != y.1 || x.2 != y.2)),
        };
        let mut counts = [0usize; 2];
        for (i, (mine, other)) in [(&a, &b), (&b, &a)].into_iter().enumerate() {
            let marks: std::collections::BTreeSet<String> = mine.iter().filter(|(n, f)| differs(f, other.get(*n))).map(|(n, _)| n.clone()).collect();
            counts[i] = marks.len();
            self.panels[i].marked = marks;
        }
        self.toast(format!("{} differ in the left panel, {} in the right (marked)", counts[0], counts[1]), false);
    }

    /// `:` / `ax`: the command line over the button bar; Enter types the command into the shell and shows it.
    fn command_line(&mut self) {
        self.hist_at = self.shell_history.len();
        self.comp = None;
        self.dialog = Some(Dialog::Input { title: String::new(), value: String::new(), cur: 0, action: InputAction::Shell });
    }

    /// `Ctrl-o` / `as`: show the shell under the panels (started in this directory the first time); Ctrl-o in it
    /// comes back, to the directory the shell is in then. The shell lives on between visits.
    fn subshell(&mut self, term: &mut Term) -> std::io::Result<()> {
        if self.subshell.is_none() {
            let dir = self.p().dir().map(Path::to_path_buf).unwrap_or_else(fsx::home);
            match crate::subshell::Subshell::start(&dir) {
                Ok(s) => self.subshell = Some(s),
                Err(e) => {
                    self.toast(format!("the shell did not start: {e}"), true);
                    return Ok(());
                }
            }
        }
        term.suspend()?;
        crossterm::terminal::enable_raw_mode()?;
        let left = self.subshell.as_mut().map(|s| s.attach());
        let cwd = self.subshell.as_ref().and_then(|s| s.cwd());
        term.resume()?;
        match left {
            Some(Ok(crate::subshell::Left::Detached)) => {}
            Some(Ok(crate::subshell::Left::Exited)) => {
                self.subshell = None;
                self.toast("the shell ended", false);
            }
            Some(Err(e)) => {
                self.subshell = None;
                self.toast(format!("the shell: {e}"), true);
            }
            None => {}
        }
        // the panel follows the shell
        if let Some(d) = cwd.filter(|d| d.is_dir())
            && self.subshell.is_some()
            && !self.p().is_trash()
            && self.p().dir() != Some(d.as_path())
        {
            self.pm().go(Place::Dir(d));
        }
        for p in &mut self.panels {
            p.reload();
        }
        Ok(())
    }

    /// `vi`: what is known about the file under the cursor (the spotter): path, kind, type, size, mode, owner,
    /// the three times, the link's target — each in the colour the listing uses for it.
    fn info(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let Some(path) = self.p().current_path() else { return };
        let Ok(md) = std::fs::symlink_metadata(&path) else {
            self.toast("no such file any more", true);
            return;
        };
        let secs = |t: std::io::Result<std::time::SystemTime>| t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64);
        let when = |t: std::io::Result<std::time::SystemTime>| match secs(t) {
            Some(t) => vec![(fsx::date_string(t), lvim_fuzzy_ui::listview::age_colour(t))],
            None => vec![("—".to_string(), "comment")],
        };
        let ft = md.file_type();
        let (kind, kind_colour, kc) = if ft.is_symlink() {
            ("symbolic link", "cyan", 'l')
        } else if md.is_dir() {
            ("directory", "blue", 'd')
        } else if md.is_file() {
            ("file", "green", '-')
        } else {
            ("special file", "magenta", 'c')
        };
        let m = md.mode();
        let mut sym = String::from(kc);
        for (i, c) in "rwxrwxrwx".chars().enumerate() {
            let bit = 0o400 >> i;
            let mut ch = if m & bit != 0 { c } else { '-' };
            if i == 2 && m & 0o4000 != 0 {
                ch = if m & 0o100 != 0 { 's' } else { 'S' };
            }
            if i == 5 && m & 0o2000 != 0 {
                ch = if m & 0o010 != 0 { 's' } else { 'S' };
            }
            if i == 8 && m & 0o1000 != 0 {
                ch = if m & 0o001 != 0 { 't' } else { 'T' };
            }
            sym.push(ch);
        }
        let dir = path.parent().map(|p| format!("{}/", fsx::tilde(p).trim_end_matches('/'))).unwrap_or_default();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into());
        let mut rows = vec![
            InfoRow { label: "path", value: vec![(dir, "teal"), (name, "yellow")] },
            InfoRow { label: "kind", value: vec![(kind.to_string(), kind_colour)] },
        ];
        if let Ok(t) = std::fs::read_link(&path) {
            rows.push(InfoRow { label: "target", value: vec![(t.display().to_string(), "cyan")] });
        }
        if md.is_file()
            && let Ok(o) = std::process::Command::new("file").arg("-b").arg("--mime-type").arg(&path).output()
            && o.status.success()
        {
            rows.push(InfoRow { label: "type", value: vec![(String::from_utf8_lossy(&o.stdout).trim().to_string(), "purple")] });
        }
        rows.push(InfoRow { label: "size", value: vec![(fsx::human_size(md.len()), "cyan"), (format!("  ({} bytes)", md.len()), "comment")] });
        rows.push(InfoRow { label: "mode", value: vec![(sym, "mode"), (format!("  {:o}", m & 0o7777), "comment")] });
        rows.push(InfoRow {
            label: "owner",
            value: vec![
                (fsx::user_name(md.uid()), look::owner_colour(md.uid())),
                (":".into(), "comment"),
                (fsx::group_name(md.gid()), look::GROUP),
                (format!("  ({}:{})", md.uid(), md.gid()), "comment"),
            ],
        });
        rows.push(InfoRow { label: "modified", value: when(md.modified()) });
        rows.push(InfoRow { label: "accessed", value: when(md.accessed()) });
        rows.push(InfoRow { label: "created", value: when(md.created()) });
        rows.push(InfoRow { label: "inode", value: vec![(md.ino().to_string(), "cyan"), ("  links ".into(), "magenta"), (md.nlink().to_string(), "orange")] });
        self.dialog = Some(Dialog::Info { title: "Info".into(), rows });
    }

    /// Ctrl-c l: permissions, owner and group together on / off (the "long" listing).
    fn toggle_long(&mut self) {
        let on = !(self.cols.get("mode") && self.cols.get("owner") && self.cols.get("group"));
        self.cols.set("mode", on);
        self.cols.set("owner", on);
        self.cols.set("group", on);
        self.save_state();
    }

    /// Ctrl-c y / Y / D: the paths of the marked items (or the one under the cursor), their names, or the
    /// panel's directory — into the clipboard: OSC 52 (kitty, zellij, over ssh) and wl-copy / xclip.
    fn copy_paths(&mut self, term: &mut Term, part: PathPart) -> std::io::Result<()> {
        let text = match part {
            PathPart::Dir => self.p().dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
            _ => {
                let t = self.p().targets();
                t.iter()
                    .map(|p| match part {
                        PathPart::Name => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        _ => p.to_string_lossy().into_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };
        if text.is_empty() {
            return Ok(());
        }
        term.write_raw(format!("\x1b]52;c;{}\x07", lvim_fuzzy_ui::util::base64(text.as_bytes())).as_bytes())?;
        clipboard_tools(&text);
        let n = text.lines().count();
        let shown = if n == 1 { text.clone() } else { format!("{n} paths") };
        self.toast(format!("copied: {shown}"), false);
        Ok(())
    }

    /// Ctrl-c L: symbolic links to the marked items (or the one under the cursor) in the other panel's
    /// directory; Tab in the dialog: absolute / relative.
    /// `al`: where the symbolic link under the cursor points, as a field to change; the link is made again (the new one beside it, then
    /// moved over the old: there is no moment without a link).
    fn retarget(&mut self) {
        let Some(e) = self.p().current().cloned().filter(|e| !e.is_parent()) else { return };
        if !matches!(e.kind, Kind::Link | Kind::LinkDir) {
            self.toast("not a symbolic link", true);
            return;
        }
        let now = e.target.clone().unwrap_or_default();
        if let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            let Some(path) = self.p().remote_path_of(&e) else { return };
            self.input(&format!("Where {} points", e.name), &now, InputAction::RemoteRetarget { remote, path });
            return;
        }
        if self.p().is_trash() {
            return;
        }
        let Some(path) = self.p().current_path() else { return };
        self.input(&format!("Where {} points", e.name), &now, InputAction::Retarget { path });
    }

    fn symlink(&mut self) {
        if self.p().is_trash() {
            return;
        }
        if let Some((remote, dir)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            // a link in this remote directory to the entry under the cursor
            let Some(e) = self.p().current().cloned().filter(|e| !e.is_parent()) else { return };
            let Some(target) = self.p().remote_path_of(&e) else { return };
            let name = format!("{}-link", e.name);
            self.input("A symbolic link here to this — its name", &name, InputAction::RemoteLink { remote, dir, target });
            return;
        }
        let targets = self.p().targets();
        let Some(dir) = self.other().dir().map(Path::to_path_buf) else {
            return;
        };
        if targets.is_empty() {
            return;
        }
        let name = if targets.len() == 1 { targets[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { String::new() };
        let title = symlink_title(targets.len(), false);
        self.input(&title, &name, InputAction::Symlink { targets, dir, relative: false });
    }

    /// Go to tab `i` (the current one is put away in its slot).
    fn go_tab(&mut self, i: usize) {
        if i == self.tab || i >= self.tabs.len() {
            return;
        }
        let Some(t) = self.tabs[i].take() else { return };
        let old = TabState {
            panels: std::mem::replace(&mut self.panels, t.panels),
            active: std::mem::replace(&mut self.active, t.active),
            quick: std::mem::replace(&mut self.quick, t.quick),
            // zoom and the viewer belong to the tab they were turned on in
            zoom: std::mem::replace(&mut self.zoom, t.zoom),
            viewer: std::mem::replace(&mut self.viewer, t.viewer),
        };
        self.tabs[self.tab] = Some(old);
        self.tab = i;
        self.pv_off = 0;
        for p in &mut self.panels {
            p.reload();
        }
    }

    /// Ctrl-c n: a new tab, right after this one, on the same two directories.
    fn new_tab(&mut self) {
        let hidden = self.p().hidden;
        let dir = |p: &Panel| p.dir().map(Path::to_path_buf).unwrap_or_else(fsx::home);
        let t = TabState {
            panels: [Panel::new(dir(&self.panels[0]), hidden), Panel::new(dir(&self.panels[1]), hidden)],
            active: self.active,
            quick: self.quick,
            zoom: false,
            viewer: false,
        };
        self.tabs.insert(self.tab + 1, Some(t));
        self.tab_names.insert(self.tab + 1, None);
        self.go_tab(self.tab + 1);
    }

    /// Ctrl-c w: close this tab (the last one stays).
    fn close_tab(&mut self) {
        if self.tabs.len() < 2 {
            self.toast("the last tab stays (F10 quits)", false);
            return;
        }
        let closing = self.tab;
        let next = if closing + 1 < self.tabs.len() { closing + 1 } else { closing - 1 };
        self.go_tab(next);
        // the closed tab is now put away in its slot: drop it; the tabs after it move one left
        self.tabs.remove(closing);
        self.tab_names.remove(closing);
        if closing < self.tab {
            self.tab -= 1;
        }
    }

    /// Close tab `i` (a middle click on its name): the current one as Ctrl-c w does, another one where it is — the
    /// current tab stays the current tab.
    fn close_tab_at(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        if i == self.tab {
            return self.close_tab();
        }
        if self.tabs.len() < 2 {
            return;
        }
        self.tabs.remove(i);
        self.tab_names.remove(i);
        if i < self.tab {
            self.tab -= 1;
        }
    }

    /// Ctrl-c ,: give this tab a name of its own (empty: its directory's name again).
    fn rename_tab(&mut self) {
        let now = self.tab_names[self.tab].clone().unwrap_or_default();
        self.input("Rename the tab (empty: the directory's name)", &now, InputAction::TabName);
    }

    /// Ctrl-c < / >: move this tab one place left / right; past the end it wraps round (the first goes last).
    fn move_tab(&mut self, d: isize) {
        let n = self.tabs.len();
        if n < 2 {
            self.toast("there is only one tab (Ctrl-c n opens another)".to_string(), false);
            return;
        }
        // the current tab lives in `panels` and its slot holds None: the slots move, the tab number follows
        if d < 0 && self.tab == 0 {
            self.tabs.rotate_left(1);
            self.tab_names.rotate_left(1);
            self.tab = n - 1;
        } else if d > 0 && self.tab == n - 1 {
            self.tabs.rotate_right(1);
            self.tab_names.rotate_right(1);
            self.tab = 0;
        } else {
            let to = (self.tab as isize + d) as usize;
            self.tabs.swap(self.tab, to);
            self.tab_names.swap(self.tab, to);
            self.tab = to;
        }
    }

    /// F2: the quick view on / off; remembered for the next run.
    fn toggle_quick(&mut self) {
        self.quick = !self.quick;
        self.pv_off = 0;
        self.save_state();
    }

    /// J / K on a media preview with positions (PDF / document pages, a video's points): move among them.
    fn seek(&mut self, d: i32) -> bool {
        if !self.quick && !self.viewer {
            return false;
        }
        let Some(path) = self.pcur() else { return false };
        let positions = match self.plug_answers.get(&(path, self.plug_skip)) {
            Some(lvim_fuzzy_ui::provided::Answer::Preview(p)) => p.positions,
            _ => 1,
        };
        if positions <= 1 {
            return false;
        }
        let to = (self.plug_skip as i32 + d).clamp(0, positions as i32 - 1) as u32;
        if to != self.plug_skip {
            self.plug_skip = to;
            self.drawer.moved();
        }
        true
    }

    /// Scroll the quick view: `n` lines, or (half) a half page in the direction of `n`. A Neovim preview
    /// gets the keys (as lfz does), the built-in one moves its offset.
    fn scroll_preview(&mut self, n: isize, half: bool) {
        if !self.quick && !self.viewer {
            return;
        }
        // a text of git: only its offset moves
        if self.view_text.is_some() {
            let step = if half { (self.term_rows / 2).max(1) as isize * n.signum() } else { n };
            self.pv_off = (self.pv_off as isize + step).max(0) as usize;
            return;
        }
        let cur = self.pcur().map(|p| p.to_string_lossy().into_owned());
        if let Some(nv) = &self.nvim {
            let shown = nv.grid.lock().unwrap().shown.clone();
            if shown.is_some() && shown == cur && cur.as_deref().is_some_and(|c| Path::new(c).is_file()) {
                let keys = match (half, n > 0) {
                    (true, true) => "<C-d>".to_string(),
                    (true, false) => "<C-u>".to_string(),
                    (false, true) => format!("{n}<C-e>"),
                    (false, false) => format!("{}<C-y>", -n),
                };
                nv.input(&keys);
                return;
            }
        }
        let step = if half { (self.term_rows / 2).max(1) as isize * n.signum() } else { n };
        self.pv_off = (self.pv_off as isize + step).max(0) as usize;
    }

    /// A different entry under the cursor: the preview starts at its top.
    fn pv_follow(&mut self) {
        let cur = self.pcur().map(|p| p.to_string_lossy().into_owned());
        if cur != self.pv_path {
            self.pv_off = 0;
            // another file: its first page / point, its picture waits a moment
            self.plug_skip = 0;
            self.drawer.moved();
        }
    }

    fn input(&mut self, title: &str, value: &str, action: InputAction) {
        self.dialog = Some(Dialog::Input { title: title.into(), value: value.into(), cur: value.chars().count(), action });
    }

    fn confirmed(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::Plugin(c) => {
                let data = c.data.clone();
                self.plugin_call(&c, data.as_deref())
            }
            ConfirmAction::Delete(paths, direct) => {
                let kind = if direct { JobKind::Delete } else { JobKind::Trash };
                self.start_job(kind, paths, None);
            }
            ConfirmAction::RemoteRm { remote, items } => {
                let steps: Vec<Vec<String>> = items
                    .iter()
                    .map(|(p, dir)| {
                        let mut v = vec!["rm".to_string(), remote.clone(), p.clone()];
                        if *dir {
                            v.push("dir".into());
                        }
                        v
                    })
                    .collect();
                let label = if items.len() == 1 { items[0].0.rsplit('/').next().unwrap_or("").to_string() } else { format!("{} items", items.len()) };
                self.remote_job(JobKind::Delete, label, steps, None);
            }
            ConfirmAction::Purge(items) => {
                let mut errs = Vec::new();
                for it in &items {
                    if let Err(e) = crate::trash::purge(it) {
                        errs.push(format!("{}: {e}", it.original.display()));
                    }
                }
                self.after_trash_op(items.len(), errs, "deleted for good");
            }
            ConfirmAction::EmptyTrash => {
                let items = crate::trash::list();
                let mut errs = Vec::new();
                for it in &items {
                    if let Err(e) = crate::trash::purge(it) {
                        errs.push(format!("{}: {e}", it.original.display()));
                    }
                }
                self.after_trash_op(items.len(), errs, "deleted for good");
            }
        }
    }

    fn after_trash_op(&mut self, n: usize, errs: Vec<String>, what: &str) {
        for p in &mut self.panels {
            p.marked.clear();
            p.reload();
        }
        if errs.is_empty() {
            self.toast(format!("{} {what}", n), false);
        } else {
            self.dialog = Some(Dialog::Message { title: format!("{} failed", errs.len()), lines: errs });
        }
    }

    // ── operations ──────────────────────────────────────────────────────────────────────────────────

    fn copy_move(&mut self, mv: bool) {
        if self.p().remote().is_some() || self.other().remote().is_some() {
            self.remote_copy_move(mv);
            return;
        }
        if self.p().is_trash() {
            if mv {
                self.restore();
            }
            return;
        }
        let src = self.p().targets();
        if src.is_empty() {
            return;
        }
        let dest = match self.other().dir() {
            Some(d) => fsx::tilde(d),
            None => String::new(),
        };
        let what =
            if src.len() == 1 { src[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { format!("{} items", src.len()) };
        let title = format!("{} {what} to", if mv { "Move" } else { "Copy" });
        let act = if mv { InputAction::MoveTo(src) } else { InputAction::CopyTo(src) };
        self.input(&title, &dest, act);
    }

    fn rename(&mut self) {
        if let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            let Some(e) = self.p().current().cloned().filter(|e| !e.is_parent()) else { return };
            let Some(path) = self.p().remote_path_of(&e) else { return };
            self.input("Rename on the remote", &e.name, InputAction::RemoteRename { remote, path });
            return;
        }
        if self.p().is_trash() {
            return;
        }
        let Some(e) = self.p().current().cloned() else { return };
        if e.is_parent() {
            return;
        }
        let Some(path) = self.p().current_path() else { return };
        self.input("Rename", &e.name, InputAction::Rename(path));
    }

    fn delete(&mut self, direct: bool) {
        if self.p().remote().is_some() {
            self.remote_delete();
            return;
        }
        if self.p().is_trash() {
            let items = self.p().trash_targets();
            if items.is_empty() {
                return;
            }
            self.dialog = Some(Dialog::Confirm {
                title: "Delete for good".into(),
                lines: vec![format!("Delete {} item(s) from the trash for good?", items.len())],
                action: ConfirmAction::Purge(items),
            });
            return;
        }
        let t = self.p().targets();
        if t.is_empty() {
            return;
        }
        let what = if t.len() == 1 { fsx::tilde(&t[0]) } else { format!("{} items", t.len()) };
        self.dialog = Some(Dialog::Confirm {
            title: if direct { "Delete for good".into() } else { "Move to the trash".into() },
            lines: vec![if direct { format!("Delete {what} for good? This cannot be undone.") } else { format!("Move {what} to the trash?") }],
            action: ConfirmAction::Delete(t, direct),
        });
    }

    fn restore(&mut self) {
        let items = self.p().trash_targets();
        let mut errs = Vec::new();
        for it in &items {
            if let Err(e) = crate::trash::restore(it, None) {
                errs.push(format!("{}: {e}", it.original.display()));
            }
        }
        self.after_trash_op(items.len() - errs.len(), errs, "restored");
    }

    fn start_command(&mut self, kind: JobKind, cmd: std::process::Command, label: String, made: Option<PathBuf>) {
        let job = wake_on(ops::start_command(kind, cmd, label, made), self.wake_tx.clone());
        self.add_job(job);
    }

    fn menu_pick(&mut self, it: MenuItem, term: &mut Term) -> std::io::Result<()> {
        match it {
            MenuItem::Plugin(c, arg, ..) => self.plugin_call(&c, arg.as_deref()),
            MenuItem::Note => {}
            MenuItem::Dir(p) => self.pm().go(Place::Dir(p)),
            MenuItem::Bookmark(b) => {
                let place = self.bookmark_place(&b);
                self.pm().go(place);
            }
            MenuItem::BookmarkRenameAsk(name) => {
                self.input("Bookmark — a new name", &name.clone(), InputAction::BookmarkRename { old: name });
            }
            MenuItem::BookmarkDelete(name) => {
                let mut list = crate::config::load_bookmarks();
                list.retain(|x| x.name != name);
                match crate::config::save_bookmarks(&list) {
                    Ok(()) => self.toast(format!("{name} removed from the bookmarks"), false),
                    Err(e) => self.toast(e, true),
                }
            }
            MenuItem::OpenWith { path, command, .. } => match command {
                Some(cmd) => self.run_detached(&lvim_fuzzy_plugin::types::expand(&cmd, &path)),
                None => self.edit(term, &path)?,
            },
            MenuItem::Action(i) => self.run_action(i, term)?,
            MenuItem::Builtin(b) => self.builtin(b, term)?,
            MenuItem::Peer(peer) => {
                let what = |d: PeerDo, t: &str| (t.to_string(), MenuItem::PeerDo(peer.clone(), d));
                let items = vec![
                    what(PeerDo::GoThere, &format!("Go to its directory ({})", peer.dir())),
                    what(PeerDo::BringHere, "Bring it to this directory"),
                    what(PeerDo::Copy, "Copy the marked into its directory"),
                    what(PeerDo::Move, "Move the marked into its directory"),
                ];
                self.dialog = Some(Dialog::Menu { title: format!("lvc {}", peer.pid), items, sel: 0 });
            }
            MenuItem::PeerDo(peer, d) => match d {
                PeerDo::GoThere => self.pm().go(Place::Dir(PathBuf::from(peer.dir()))),
                PeerDo::BringHere => {
                    if let Some(here) = self.p().dir().map(|d| d.to_string_lossy().into_owned())
                        && let Err(e) = crate::instances::send(peer.pid, &[format!("cd {here}")])
                    {
                        self.toast(e, true);
                    }
                }
                PeerDo::Copy | PeerDo::Move => {
                    let src = self.p().targets();
                    if !src.is_empty() {
                        let mv = matches!(d, PeerDo::Move);
                        let act = if mv { InputAction::MoveTo(src) } else { InputAction::CopyTo(src) };
                        let title = format!("{} to lvc {}", if mv { "Move" } else { "Copy" }, peer.pid);
                        self.input(&title, peer.dir(), act);
                    }
                }
            },
        }
        Ok(())
    }

    /// Ctrl-c I: the other running instances.
    fn instances_menu(&mut self) {
        let peers = crate::instances::peers();
        if peers.is_empty() {
            self.toast("no other lvc runs", false);
            return;
        }
        let mut items = Vec::new();
        let mut cells = Vec::new();
        for p in peers {
            let (l, r) = (fsx::tilde(Path::new(&p.left)), fsx::tilde(Path::new(&p.right)));
            cells.push(vec![(p.pid.to_string(), "yellow".into()), (l.clone(), "blue".into()), ("|".into(), "comment".into()), (r.clone(), "blue".into())]);
            items.push((format!("{} {l} {r}", p.pid), MenuItem::Peer(p)));
        }
        self.dialog = Some(Dialog::Pick { title: "Other lvc".into(), items, cells, query: String::new(), sel: 0, typing: false });
    }

    fn builtin(&mut self, b: Builtin, term: &mut Term) -> std::io::Result<()> {
        match b {
            Builtin::Copy => self.copy_move(false),
            Builtin::Move => self.copy_move(true),
            Builtin::Rename => {
                if self.p().marked.len() > 1 {
                    self.bulk_rename(term)?;
                } else {
                    self.rename();
                }
            }
            Builtin::NewFile => self.new_file(),
            Builtin::Trash => self.delete(self.cfg.delete == Delete::Direct),
            Builtin::Delete => self.delete(true),
            Builtin::Chmod => self.chmod(),
            Builtin::Chown => self.chown(),
            Builtin::Compress => self.compress(),
            Builtin::Extract => self.extract(),
            Builtin::Edit => self.edit_current(term)?,
            Builtin::View => {
                self.toggle_quick();
            }
            Builtin::Find => self.find(term, false)?,
            Builtin::Grep => self.find(term, true)?,
            Builtin::Goto => {
                let d = self.p().dir().map(fsx::tilde).unwrap_or_default();
                self.input("Go to directory", &d, InputAction::Goto)
            }
            Builtin::Bookmarks => self.bookmarks(),
            Builtin::Shell => self.command_line(),
            Builtin::TrashView => {
                if self.p().is_trash() {
                    self.pm().back_in_history();
                } else {
                    self.pm().go(Place::Trash);
                }
            }
            Builtin::Hidden => {
                let p = self.pm();
                p.hidden = !p.hidden;
                p.reload();
            }
            Builtin::Long => self.toggle_long(),
            Builtin::Sort => {
                let p = self.pm();
                p.sort = p.sort.next();
                p.reload();
            }
            Builtin::Swap => self.panels.swap(0, 1),
            Builtin::Undo => self.undo_last(),
            Builtin::Reload => {
                for p in &mut self.panels {
                    p.reload();
                }
            }
            Builtin::Notifications => self.notifications(),
            Builtin::Settings => self.dialog = Some(Dialog::Settings { tab: 0, sel: 0 }),
            Builtin::Cd => self.cd_choice(),
            Builtin::Help => {
                self.help = true;
                self.help_sel = 0;
                self.help_off = 0;
            }
        }
        Ok(())
    }

    /// F9: the built-in operations, then every user action (config and plugins) with its key and where
    /// it comes from.
    fn action_menu(&mut self) {
        // columns: where the command is (orange), what it is, whose it is (dim)
        let mut items: Vec<(String, MenuItem)> = Vec::new();
        let mut cells: Vec<Vec<(String, String)>> = Vec::new();
        for (b, title, key) in BUILTINS {
            let k = self.show_key(key);
            cells.push(vec![(k.clone(), "orange".into()), (title.to_string(), String::new()), (String::new(), "comment".into())]);
            items.push((format!("{k} {title}"), MenuItem::Builtin(*b)));
        }
        for (i, a) in self.actions.iter().enumerate() {
            let key = a.key.as_ref().map(|k| self.show_key(&k.text)).unwrap_or_default();
            let src = if a.source == "config" { String::new() } else { format!("({})", a.source) };
            cells.push(vec![(key.clone(), "orange".into()), (a.title.clone(), String::new()), (src.clone(), "comment".into())]);
            items.push((format!("{key} {} {src}", a.title), MenuItem::Action(i)));
        }
        self.dialog = Some(Dialog::Pick { title: "Menu".into(), items, cells, query: String::new(), sel: 0, typing: false });
    }

    fn action_ctx(&self) -> crate::plugins::Ctx {
        let p = self.p();
        crate::plugins::Ctx {
            file: p.current().filter(|e| !e.is_parent()).map(|e| p.path_of(e)),
            files: p.targets(),
            dir: p.dir().map(Path::to_path_buf).unwrap_or_else(fsx::home),
            other: self.other().dir().map(Path::to_path_buf),
        }
    }

    /// Run user action `i` in its mode (see plugins::Mode).
    fn run_action(&mut self, i: usize, term: &mut Term) -> std::io::Result<()> {
        use crate::plugins::Mode;
        let a = self.actions[i].clone();
        if let Some(call) = &a.call {
            let c = PluginCall { plugin: a.source.clone(), call: call.clone(), data: None };
            // something is on its way: a status card, which its answer replaces
            self.notify("status", &short_name(&a.source), &format!("{}…", a.title));
            self.plugin_call(&c, None);
            return Ok(());
        }
        let ctx = self.action_ctx();
        let mut cmd = crate::plugins::command(&a.command, &ctx, a.dir.as_deref());
        match a.mode {
            Mode::Wait | Mode::Tty => {
                term.suspend()?;
                if let Err(e) = cmd.status() {
                    eprintln!("lvc: {}: {e}", a.title);
                }
                if a.mode == Mode::Wait {
                    eprint!("\n[lvc] {} — press a key to return ", a.title);
                    crossterm::terminal::enable_raw_mode()?;
                    loop {
                        if let Event::Key(_) = event::read()? {
                            break;
                        }
                    }
                }
                term.resume()?;
                if a.reload || a.mode == Mode::Tty {
                    for p in &mut self.panels {
                        p.reload();
                    }
                }
            }
            Mode::Silent | Mode::Control => {
                let tx = self.act_tx.clone();
                let wake = self.wake_tx.clone();
                let control = a.mode == Mode::Control;
                cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
                std::thread::spawn(move || {
                    let done = match cmd.output() {
                        Ok(o) => ActionDone {
                            title: a.title.clone(),
                            lines: String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect(),
                            control,
                            reload: a.reload,
                            ok: o.status.success(),
                            err: String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("").to_string(),
                        },
                        Err(e) => ActionDone { title: a.title.clone(), lines: Vec::new(), control, reload: false, ok: false, err: e.to_string() },
                    };
                    let _ = tx.send(done);
                    let _ = wake.send(());
                });
            }
        }
        Ok(())
    }

    fn action_done(&mut self, d: ActionDone) {
        use crate::plugins::parse_instr;
        if !d.ok {
            self.toast(format!("{}: {}", d.title, if d.err.is_empty() { "failed" } else { &d.err }), true);
        } else if !d.control {
            self.toast(format!("{}: done", d.title), false);
        }
        if d.reload {
            for p in &mut self.panels {
                p.reload();
            }
        }
        if !d.control {
            return;
        }
        for line in &d.lines {
            let Some(ins) = parse_instr(line) else { continue };
            self.apply_instr(ins, None);
        }
    }

    /// Call a plugin function: the host starts the plugin if it is not running and sends the context; the
    /// answer comes out of `pump_procs`.
    fn plugin_call(&mut self, c: &PluginCall, arg: Option<&str>) {
        let cx = self.action_ctx();
        let dirs: Vec<PathBuf> = std::iter::once(cx.dir.clone()).chain(cx.other.clone()).collect();
        let mut ctx = cx.to_json(&c.call, arg, self.active);
        // what a plugin needs to act on the panel: the targets' names, where the panel is (a server: the ssh way in), the note it left itself
        let (names, dir_names, key) = {
            let p = self.p();
            let names: Vec<String> = if p.marked.is_empty() {
                p.current().filter(|e| !e.is_parent()).map(|e| vec![e.name.clone()]).unwrap_or_default()
            } else {
                p.marked.iter().cloned().collect()
            };
            let dir_names: Vec<String> = names.iter().filter(|n| p.entries.iter().any(|e| &e.name == *n && e.is_dir())).cloned().collect();
            (names, dir_names, p.place_key())
        };
        ctx["data"] = serde_json::json!(c.data);
        // the places the panels are on (a connection of a places plugin): which of its connections are open
        let mut places: Vec<serde_json::Value> = Vec::new();
        for p in self.panels.iter().chain(self.tabs.iter().flatten().flat_map(|t| t.panels.iter())) {
            if let Some((remote, path)) = p.remote() {
                places.push(serde_json::json!({"remote": remote, "path": path}));
            }
        }
        ctx["places"] = serde_json::json!(places);
        ctx["names"] = serde_json::json!(names);
        ctx["dirs"] = serde_json::json!(dir_names);
        if let Some((remote, path)) = key {
            if let Some(r) = &remote {
                ctx["ssh"] = self.ssh_of(r).unwrap_or_default();
                ctx["dir"] = serde_json::json!(path);
            }
            ctx["remote"] = serde_json::json!(remote);
        }
        let dirs = if ctx["remote"].is_null() { dirs } else { Vec::new() };
        if let Err(e) = self.host.call(&c.plugin, &c.call, ctx, &dirs) {
            self.toast(e, true);
        }
    }

    /// What the plugins answered (or failed to) since the last look; then the events they asked for.
    fn pump_procs(&mut self) {
        use lvim_fuzzy_plugin::Out;
        for o in self.host.poll() {
            match o {
                Out::Answer { plugin, call, text, .. } => {
                    // the status card of this call is answered: it goes, what the answer says replaces it
                    let who = short_name(&plugin);
                    self.toasts.retain(|t| !(t.level == 2 && t.title == who));
                    let from = PluginCall { plugin, call, data: None };
                    self.apply_responses(Some(&from), &text);
                }
                Out::Failed { text, .. } => self.toast(text, true),
            }
        }
        self.pump_previews();
        self.pump_events();
    }

    /// `v p`: play the sound or video under the cursor in the preview (again: its keys on again), and turn the
    /// player's keys on.
    fn play_current(&mut self) {
        let Some(path) = self.pcur() else { return };
        let media = matches!(lvim_fuzzy_ui::media::kind_of(&path), Some(lvim_fuzzy_ui::media::Kind::Audio | lvim_fuzzy_ui::media::Kind::Video));
        if !media {
            self.toast("not a sound or a video", true);
            return;
        }
        if self.player.path() != Some(path.as_path()) {
            let area = self.pv_inner.unwrap_or(Rect { x: 0, y: 0, w: 80, h: 24 });
            self.player.start(&path, area, false);
        }
        self.player_mode = true;
    }

    /// The player follows the cursor: on another file it stops.
    fn player_follow(&mut self) {
        let Some(playing) = self.player.path().map(Path::to_path_buf) else { return };
        if self.pcur().as_deref() != Some(playing.as_path()) {
            self.player.stop();
            self.player_mode = false;
        }
    }

    /// The preview plugins' answers, kept per file; the next draw uses them.
    fn pump_previews(&mut self) {
        if !self.plug_previews {
            return;
        }
        for r in self.plug.poll() {
            if self.plug_wait.as_ref().is_some_and(|(t, ..)| *t == r.ticket) {
                self.plug_wait = None;
            }
            let skip = r.extra["skip"].as_u64().unwrap_or(0) as u32;
            let answer = r.answer.and_then(|text| lvim_fuzzy_ui::provided::parse(&text)).unwrap_or(lvim_fuzzy_ui::provided::Answer::Pass);
            if self.plug_answers.len() > 256 {
                self.plug_answers.clear();
            }
            self.plug_answers.insert((r.path, skip), answer);
        }
    }

    /// The preview a plugin gives `path`: Some(true) = drawn (or being asked: "…"), Some(false) = a plugin says
    /// Neovim shows it (`nvim`) / the built-in highlighter does (`builtin`) — see `PluginShow` — None = no plugin
    /// has anything to say, the built-in providers go on.
    fn draw_plugin_preview(&mut self, cv: &mut Canvas, l: &Look, inner: Rect, path: &Path) -> PluginShow {
        if !self.plug_previews {
            return PluginShow::NotMine;
        }
        let skip = self.plug_skip;
        match self.plug_answers.get(&(path.to_path_buf(), skip)).cloned() {
            Some(lvim_fuzzy_ui::provided::Answer::Pass) => PluginShow::NotMine,
            Some(lvim_fuzzy_ui::provided::Answer::Preview(p)) => {
                if p.missing.is_empty() {
                    match p.renderer.as_deref() {
                        Some("nvim") => return PluginShow::Nvim,
                        Some("builtin") => return PluginShow::Builtin,
                        _ => {}
                    }
                }
                let key = format!("{}|{skip}", path.display());
                self.drawer.draw(cv, l, inner, &p, &key, &mut self.pv_off);
                PluginShow::Drawn
            }
            None => {
                let asked = self.plug_wait.as_ref().is_some_and(|(_, p, k)| p == path && *k == skip);
                if !asked {
                    let (pw, ph) = lvim_fuzzy_ui::provided::wanted_px(inner);
                    let extra = serde_json::json!({"cols": inner.w, "rows": inner.h, "host": "lvim-fuzzy-commander", "skip": skip, "max_px": [pw, ph]});
                    match self.plug.request(path, extra) {
                        Some(t) => self.plug_wait = Some((t, path.to_path_buf(), skip)),
                        None => {
                            self.plug_answers.insert((path.to_path_buf(), skip), lvim_fuzzy_ui::provided::Answer::Pass);
                            return PluginShow::NotMine;
                        }
                    }
                }
                cv.put(inner.x + 1, inner.y, "…", l.counter, inner.x + inner.w);
                PluginShow::Drawn
            }
        }
    }

    /// The directory, the file under the cursor and the marks (as the host compares them for the events).
    fn event_state(&self) -> (String, String, String) {
        let ctx = self.action_ctx();
        // the marks only (`files` also holds the entry under the cursor when nothing is marked)
        let mut m: Vec<&String> = self.p().marked.iter().collect();
        m.sort();
        (
            ctx.dir.to_string_lossy().into_owned(),
            ctx.file.as_ref().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
            m.into_iter().cloned().collect::<Vec<_>>().join("\n"),
        )
    }

    /// The JSON an event carries: the context, and the event's name.
    fn event_params(&self, event: &str) -> serde_json::Value {
        let mut p = self.action_ctx().to_json("", None, self.active);
        p["event"] = serde_json::Value::from(event);
        p
    }

    fn pump_events(&mut self) {
        if self.host.defs().iter().all(|d| d.events.is_empty()) {
            return;
        }
        let now = self.event_state();
        let params: Vec<(&str, serde_json::Value)> = ["cd", "cursor", "selection"].into_iter().map(|e| (e, self.event_params(e))).collect();
        self.host.pump_events(&now, |ev| params.iter().find(|(n, _)| *n == ev).map(|(_, v)| v.clone()).unwrap_or_default());
    }

    /// At the end: `quit` to the processes that asked for it, then the plugins are closed.
    fn stop_procs(&mut self) {
        let quit = self.event_params("quit");
        self.host.stop(|_| quit.clone());
    }

    /// `f` on every panel of every tab.
    fn each_panel(&mut self, mut f: impl FnMut(&mut Panel)) {
        self.panels.iter_mut().for_each(&mut f);
        self.tabs.iter_mut().flatten().for_each(|t| t.panels.iter_mut().for_each(&mut f));
        // (the quick view of a folder is a panel too: the plugins' columns and marks reach it)
        if let Some((_, p)) = self.pv_panel.as_mut() {
            f(p);
        }
    }

    /// Apply a plugin's answer; a bad one is shown as an error.
    fn apply_responses(&mut self, from: Option<&PluginCall>, answer: &str) {
        match crate::plugins::parse_response(answer) {
            Ok(list) => {
                for ins in list {
                    self.apply_instr(ins, from);
                }
            }
            Err(e) => self.toast(format!("plugin answer: {e}"), true),
        }
    }

    /// One instruction. `from` is the plugin the answer came from — the interactive ones (`input`,
    /// `confirm`, `menu`) call back into it.
    fn apply_instr(&mut self, ins: crate::plugins::Instr, from: Option<&PluginCall>) {
        use crate::plugins::Instr;
        let back = |then: &str, data: Option<String>| from.map(|f| PluginCall { call: then.to_string(), data, ..f.clone() });
        match ins {
            Instr::Cd(p) => {
                let p = self.resolve(&p.to_string_lossy());
                if p.is_dir() {
                    self.pm().go(Place::Dir(p));
                }
            }
            Instr::OtherCd(p) => {
                let p = self.resolve(&p.to_string_lossy());
                if p.is_dir() {
                    let o = 1 - self.active;
                    self.panels[o].go(Place::Dir(p));
                }
            }
            Instr::Cells { column, dir, remote, cells, flags } => {
                let key = (remote, dir);
                let map: std::collections::HashMap<String, Vec<(String, String)>> = cells.into_iter().collect();
                let flags: std::collections::HashMap<String, Vec<String>> = flags.into_iter().collect();
                self.each_panel(|p| {
                    if p.place_key().as_ref() == Some(&key) {
                        p.plugin_cells.insert(column.clone(), (key.clone(), map.clone()));
                        p.plugin_flags.insert(column.clone(), (key.clone(), flags.clone()));
                    }
                });
            }
            Instr::Bar { bar, dir, remote, segments } => {
                let key = (remote, dir);
                self.each_panel(|p| {
                    if p.place_key().as_ref() == Some(&key) {
                        p.plugin_bars.insert(bar.clone(), (key.clone(), segments.clone()));
                    }
                });
            }
            Instr::State { dir, remote, flags } => {
                let (Some(from), key) = (from, (remote, dir)) else { return };
                let plugin = from.plugin.clone();
                self.each_panel(|p| {
                    if p.place_key().as_ref() == Some(&key) {
                        p.plugin_state.insert(plugin.clone(), crate::panel::PluginState { key: key.clone(), flags: flags.clone() });
                    }
                });
            }
            Instr::Select(n) => self.pm().select_name(&n),
            Instr::Mark(n) => {
                if self.p().entries.iter().any(|e| e.name == n) {
                    self.pm().marked.insert(n);
                }
            }
            Instr::Reload => {
                for p in &mut self.panels {
                    p.reload();
                }
            }
            Instr::Message(m) => self.toast(m, false),
            Instr::Error(m) => self.toast(m, true),
            Instr::Input { prompt, value, then, data } => match back(&then, data) {
                Some(c) => self.input(&prompt, &value, InputAction::Plugin(c)),
                None => self.toast("`input` needs a plugin with a runtime", true),
            },
            Instr::Confirm { title, text, then, data } => match back(&then, data) {
                Some(c) => {
                    self.dialog = Some(Dialog::Confirm {
                        title: title.unwrap_or_else(|| "Plugin".into()),
                        lines: text.lines().map(str::to_string).collect(),
                        action: ConfirmAction::Plugin(c),
                    })
                }
                None => self.toast("`confirm` needs a plugin with a runtime", true),
            },
            Instr::Menu { title, items } => {
                let Some(f) = from else {
                    self.toast("`menu` needs a plugin with a runtime", true);
                    return;
                };
                if items.is_empty() {
                    return;
                }
                let cells: Vec<Vec<(String, String)>> =
                    if items.iter().any(|m| !m.cells.is_empty()) { items.iter().map(|m| m.cells.clone()).collect() } else { Vec::new() };
                let items = items
                    .into_iter()
                    .map(|m| {
                        (m.label, MenuItem::Plugin(PluginCall { call: m.call, data: None, ..f.clone() }, m.arg, m.keys, m.enter.unwrap_or_else(|| "go".into())))
                    })
                    .collect();
                // a plugin's list has the search field, as the bookmarks' has
                self.dialog = Some(Dialog::Pick { title, items, cells, query: String::new(), sel: 0, typing: false });
            }
            Instr::Text(t) => {
                let keep = self.viewer && self.view_text.is_some();
                let cur = t.current.min(t.anchors.len().saturating_sub(1));
                self.pv_line = t.anchors.get(cur).copied();
                self.view_text = Some(ViewText {
                    title: t.title,
                    lines: t.lines,
                    spans: t.spans,
                    diff_style: t.diff,
                    anchors: t.anchors,
                    cur,
                    keys: t.keys,
                    from: from.map(|f| PluginCall { data: t.data, ..f.clone() }),
                });
                self.viewer = true;
                if !keep {
                    self.pv_off = 0;
                }
            }
            Instr::Form(spec) => {
                let Some(f) = from else {
                    self.toast("`form` needs a plugin with a runtime", true);
                    return;
                };
                let mut vals = spec.values.clone();
                for fl in &spec.fields {
                    if fl.choice && !vals.contains_key(&fl.id) {
                        vals.insert(fl.id.clone(), fl.options.first().map(|(_, v)| v.clone()).unwrap_or_default());
                    }
                }
                self.dialog = Some(Dialog::Form { spec, vals, focus: 0, open: None, from: f.clone() });
            }
            Instr::Go { remote, path } => self.pm().go(Place::Remote { remote, path }),
            Instr::Leave { remote } => {
                self.each_panel(|p| {
                    if p.remote().is_some_and(|(r, _)| r == remote) {
                        p.leave_remote();
                    }
                });
                self.remote_reset();
            }
            Instr::Reconfigure => {
                if let Some(f) = from {
                    let own = self.cfg.plugins.get(&f.plugin).and_then(|v| v.as_table()).cloned().unwrap_or_default();
                    let _ = self.host.configure(&f.plugin, &crate::config::plugins_dir(), &own);
                }
                self.remote_reset();
            }
            Instr::Close => self.close_viewer(),
            Instr::Refresh => self.columns_refresh(),
            Instr::Badge { text, colour } => {
                let Some(f) = from else { return };
                if text.is_empty() {
                    self.badges.remove(&f.plugin);
                } else {
                    self.badges.insert(f.plugin.clone(), (text, colour));
                }
            }
            Instr::Notify { level, title, text } => {
                let who = if title.is_empty() { from.map(|f| short_name(&f.plugin)).unwrap_or_default() } else { title };
                self.notify(&level, &who, &text);
            }
            Instr::Preview(t) => {
                self.dialog = Some(Dialog::Message { title: "Preview".into(), lines: t.lines().map(str::to_string).collect() });
            }
        }
    }

    /// Ctrl-z: take the last operation back (a move / rename moves back, a trashing is restored, a copy or
    /// a new directory goes to the trash).
    fn undo_last(&mut self) {
        let Some(ops_) = self.undo.pop() else {
            self.toast("nothing to undo", false);
            return;
        };
        let mut errs = Vec::new();
        let mut again: Vec<Redo> = Vec::new();
        let n = ops_.len();
        for u in ops_.into_iter().rev() {
            let r = match &u {
                ops::Undo::Moved { from, to } => {
                    if from.symlink_metadata().is_ok() {
                        Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} exists", from.display())))
                    } else {
                        ops::move_path(to, from, &mut |_| true).map(|()| again.push(Redo::Move { from: from.clone(), to: to.clone() }))
                    }
                }
                ops::Undo::Trashed(it) => crate::trash::restore(it, None).map(|_| again.push(Redo::Trash(it.original.clone()))),
                ops::Undo::Created(p) => crate::trash::trash(p).map(|item| again.push(Redo::Restore(item))),
            };
            if let Err(e) = r {
                errs.push(format!("{e}"));
            }
        }
        // redo does them again in the order they were first done
        again.reverse();
        if !again.is_empty() {
            self.redo.push(again);
        }
        self.after_trash_op(n - errs.len(), errs, "undone (R does it again)");
    }

    /// `R`: what the last undo took back is done again (and can be undone again).
    fn redo_last(&mut self) {
        let Some(items) = self.redo.pop() else {
            self.toast("nothing to redo", false);
            return;
        };
        let mut errs = Vec::new();
        let mut undo: Vec<ops::Undo> = Vec::new();
        let n = items.len();
        for r in items {
            let res = match r {
                Redo::Move { from, to } => {
                    if to.symlink_metadata().is_ok() {
                        Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("{} exists", to.display())))
                    } else {
                        ops::move_path(&from, &to, &mut |_| true).map(|()| undo.push(ops::Undo::Moved { from, to }))
                    }
                }
                Redo::Trash(p) => crate::trash::trash(&p).map(|item| undo.push(ops::Undo::Trashed(item))),
                Redo::Restore(item) => crate::trash::restore(&item, None).map(|p| undo.push(ops::Undo::Created(p))),
            };
            if let Err(e) = res {
                errs.push(format!("{e}"));
            }
        }
        if !undo.is_empty() {
            self.undo.push(undo);
        }
        self.after_trash_op(n - errs.len(), errs, "done again (u takes it back)");
    }

    fn new_file(&mut self) {
        if let Some((remote, dir)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            self.input("New on the remote — a name ending in / is a directory", "", InputAction::RemoteNew { remote, dir });
            return;
        }
        if !self.p().is_trash() {
            self.input("New — a name ending in / is a directory", "", InputAction::NewFile)
        }
    }

    fn chmod(&mut self) {
        if self.p().is_trash() {
            return;
        }
        if let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            let p = self.p();
            let names: Vec<String> = if p.marked.is_empty() {
                p.current().filter(|e| !e.is_parent()).map(|e| e.name.clone()).into_iter().collect()
            } else {
                p.marked.iter().cloned().collect()
            };
            let paths: Vec<PathBuf> = p.entries.iter().filter(|e| names.contains(&e.name)).filter_map(|e| p.remote_path_of(e)).map(PathBuf::from).collect();
            if paths.is_empty() {
                return;
            }
            let (base, is_dir) = p.current().filter(|e| !e.is_parent()).map(|e| (e.mode & 0o7777, e.is_dir())).unwrap_or((0o644, false));
            let value = format!("{base:o}");
            self.dialog = Some(Dialog::Mode { paths, remote: Some(remote), cur: value.chars().count(), value, base, is_dir, bits: base, focus: 0 });
            return;
        }
        let t = self.p().targets();
        if t.is_empty() {
            return;
        }
        let (base, is_dir) = self.p().current().filter(|e| !e.is_parent()).map(|e| (e.mode & 0o7777, e.is_dir())).unwrap_or((0o644, false));
        let value = format!("{base:o}");
        self.dialog = Some(Dialog::Mode { paths: t, remote: None, cur: value.chars().count(), value, base, is_dir, bits: base, focus: 0 });
    }

    /// Ctrl-c O: the owner and group of the marked items (or the one under the cursor), chosen from the
    /// real users and groups.
    fn chown(&mut self) {
        if self.p().is_trash() {
            return;
        }
        if let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            // the REAL users and groups are the remote machine's own: asked for first, the dialog opens with the answer
            let p = self.p();
            let names: Vec<String> = if p.marked.is_empty() {
                p.current().filter(|e| !e.is_parent()).map(|e| e.name.clone()).into_iter().collect()
            } else {
                p.marked.iter().cloned().collect()
            };
            let paths: Vec<String> = p.entries.iter().filter(|e| names.contains(&e.name)).filter_map(|e| p.remote_path_of(e)).collect();
            if paths.is_empty() {
                return;
            }
            let owner = p.current().filter(|e| !e.is_parent()).map(|e| (e.uid, e.gid)).unwrap_or((0, 0));
            let ctx = serde_json::json!({"remote": remote, "path": "/"});
            match self.remote_client().call("users", ctx) {
                Ok(tag) => {
                    self.remote_tasks.insert(tag, RemoteTask::Users { remote, paths, owner });
                    self.toast("reading the users of the remote machine …", false);
                }
                Err(e) => self.toast(format!("remote: {e}"), true),
            }
            return;
        }
        let t = self.p().targets();
        if t.is_empty() {
            return;
        }
        let (cu, cg) = self
            .p()
            .current()
            .filter(|e| !e.is_parent())
            .map(|e| (fsx::user_name(e.uid), fsx::group_name(e.gid)))
            .unwrap_or_else(|| (fsx::user_name(unsafe { libc::geteuid() }), fsx::group_name(unsafe { libc::getegid() })));
        let mut users = fsx::real_users();
        let mut groups = fsx::real_groups();
        // the current ones are always there (a service account owning the file, say)
        if !users.contains(&cu) {
            users.insert(0, cu.clone());
        }
        if !groups.contains(&cg) {
            groups.insert(0, cg.clone());
        }
        let user = users.iter().position(|u| u == &cu).unwrap_or(0);
        let group = groups.iter().position(|g| g == &cg).unwrap_or(0);
        let members = fsx::group_members(&groups[group]);
        self.dialog = Some(Dialog::Owner { paths: t, users, groups, user, group, members, remote: None, focus: 0, open: None });
    }

    /// `bl`: the places kept with `ba`, then the bookmarks of the config, then the directories visited.
    fn bookmarks(&mut self) {
        let mut items: Vec<(String, MenuItem)> = Vec::new();
        let mut cells: Vec<Vec<(String, String)>> = Vec::new();
        for b in crate::config::load_bookmarks() {
            let at = self.bookmark_at(&b);
            cells.push(vec![
                ("★".into(), "yellow".into()),
                (b.name.clone(), "yellow".into()),
                (at.clone(), if b.remote.is_some() { "orange" } else { "blue" }.into()),
            ]);
            items.push((format!("★ {} {at}", b.name), MenuItem::Bookmark(b)));
        }
        let mut bm: Vec<(&String, &String)> = self.cfg.bookmarks.iter().collect();
        bm.sort();
        for (name, path) in bm {
            let p = self.resolve(path);
            cells.push(vec![(" ".into(), String::new()), (name.clone(), "teal".into()), (fsx::tilde(&p), "blue".into())]);
            items.push((format!("{name} {}", fsx::tilde(&p)), MenuItem::Dir(p)));
        }
        if items.is_empty() {
            self.toast("no bookmarks yet: ba keeps the place you are in", false);
            return;
        }
        self.dialog = Some(Dialog::Pick { title: "Bookmarks".into(), items, cells, query: String::new(), sel: 0, typing: false });
    }

    /// Where a bookmark leads, as text: `server:/path` for a remote, `~/path` for a folder here.
    fn bookmark_at(&self, b: &crate::config::Bookmark) -> String {
        match &b.remote {
            Some(r) => format!("{r}:{}", b.path),
            None => fsx::tilde(&self.resolve(&b.path)),
        }
    }

    /// The kept places as a list to pick from (`bd`, `br`): `(item for an entry)`.
    fn bookmark_pick(&mut self, title: &str, none: &str, make: impl Fn(String) -> MenuItem) {
        let list = crate::config::load_bookmarks();
        if list.is_empty() {
            self.toast(none, false);
            return;
        }
        let mut items = Vec::new();
        let mut cells = Vec::new();
        for b in list {
            let at = self.bookmark_at(&b);
            cells.push(vec![
                ("★".into(), "yellow".into()),
                (b.name.clone(), "yellow".into()),
                (at.clone(), if b.remote.is_some() { "orange" } else { "blue" }.into()),
            ]);
            items.push((format!("★ {} {at}", b.name), make(b.name)));
        }
        self.dialog = Some(Dialog::Pick { title: title.into(), items, cells, query: String::new(), sel: 0, typing: false });
    }

    /// The bookmarked folders, read again when the file changes (another lvc may have written it): the type column marks them.
    /// Reads the bookmarks again when the file changed (another lvc kept a place); true then — the screen shows them.
    fn bookmarks_sync(&mut self) -> bool {
        let stamp = std::fs::metadata(crate::config::bookmarks_path()).and_then(|m| m.modified()).ok();
        if stamp == self.bookmark_stamp {
            return false;
        }
        self.bookmark_stamp = stamp;
        self.bookmark_set = crate::config::load_bookmarks().into_iter().map(|b| (b.remote, norm_path(&b.path))).collect();
        true
    }

    /// `bd`: a list of the kept places; Enter removes the one chosen.
    fn bookmark_delete_list(&mut self) {
        self.bookmark_pick("Delete a bookmark", "no bookmarks to delete: ba keeps the place you are in", MenuItem::BookmarkDelete);
    }

    /// `br`: a list of the kept places; Enter asks for the new name of the one chosen.
    fn bookmark_rename_list(&mut self) {
        self.bookmark_pick("Rename a bookmark", "no bookmarks to rename: ba keeps the place you are in", MenuItem::BookmarkRenameAsk);
    }

    /// `ba`: keep the place the panel is in under a name.
    fn bookmark_add(&mut self) {
        let (remote, path, name) = match &self.p().place {
            Place::Dir(d) if self.p().archive.is_none() => {
                (None, d.to_string_lossy().into_owned(), d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into()))
            }
            Place::Remote { remote, path } => {
                let base = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("");
                (Some(remote.clone()), path.clone(), if base.is_empty() { remote.clone() } else { format!("{remote}-{base}") })
            }
            _ => {
                self.toast("nothing to keep here: go to a folder first", true);
                return;
            }
        };
        self.input("Bookmark — a name for this place", &name, InputAction::BookmarkAdd { remote, path });
    }

    /// Where a kept bookmark leads.
    fn bookmark_place(&self, b: &crate::config::Bookmark) -> Place {
        match &b.remote {
            Some(r) => Place::Remote { remote: r.clone(), path: b.path.clone() },
            None => Place::Dir(self.resolve(&b.path)),
        }
    }

    /// The keys of a list besides Enter and the moves: of the bookmarks, then of the git lists. Returns whether the key was taken.
    fn menu_key(&mut self, it: &MenuItem, c: char) -> bool {
        // a plugin's item: its own keys call the plugin back (with a yes / no first when the key asks)
        if let MenuItem::Plugin(call, arg, keys, _) = it {
            let Some(k) = keys.iter().find(|k| k.key == c) else { return false };
            let (arg, call) = (k.arg.clone().or_else(|| arg.clone()), PluginCall { call: k.call.clone(), data: None, ..call.clone() });
            match &k.confirm {
                Some(text) => {
                    let call = PluginCall { data: arg, ..call };
                    self.dialog = Some(Dialog::Confirm {
                        title: k.label.clone(),
                        lines: text.lines().map(str::to_string).collect(),
                        action: ConfirmAction::Plugin(call),
                    });
                }
                None => self.plugin_call(&call, arg.as_deref()),
            }
            return true;
        }
        if let MenuItem::OpenWith { path, engine, label, command } = it {
            if c != 'd' {
                return false;
            }
            self.set_open_default(path, engine, label, command.as_deref());
            return true;
        }
        let MenuItem::Bookmark(b) = it else { return false };
        match c {
            'd' => {
                let mut list = crate::config::load_bookmarks();
                list.retain(|x| x.name != b.name);
                match crate::config::save_bookmarks(&list) {
                    Ok(()) => self.toast(format!("{} removed from the bookmarks", b.name), false),
                    Err(e) => self.toast(e, true),
                }
                // the list again, without it
                self.bookmarks();
                true
            }
            'r' => {
                self.input("Bookmark — a new name", &b.name, InputAction::BookmarkRename { old: b.name.clone() });
                true
            }
            'o' => {
                let place = self.bookmark_place(b);
                let o = 1 - self.active;
                self.panels[o].go(place);
                true
            }
            _ => false,
        }
    }

    /// Alt-a: extract the archive under the cursor into `<other panel>/<archive stem>/`.
    /// Where an archive is unpacked: the other panel's directory — but not when that panel is hidden by the quick view, or is a directory
    /// this user cannot write to (`/home`, a read-only mount): then beside the archive, in the directory of this panel.
    fn unpack_base(&self) -> Option<PathBuf> {
        let own = self.p().dir().map(Path::to_path_buf);
        let writable = |d: &Path| {
            std::ffi::CString::new(d.as_os_str().as_encoded_bytes()).is_ok_and(|c| {
                // SAFETY: `c` is a valid NUL-terminated path for the whole call
                unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
            })
        };
        match self.other().dir().map(Path::to_path_buf) {
            Some(o) if !self.quick && writable(&o) => Some(o),
            _ => own.filter(|d| writable(d)).or_else(|| self.other().dir().map(Path::to_path_buf)),
        }
    }

    fn extract(&mut self) {
        let Some(e) = self.p().current().cloned() else { return };
        if self.p().remote().is_some() {
            // a remote archive: downloaded, then unpacked into the other panel's directory
            if crate::archive::format(&e.name).is_none() {
                self.toast("not an archive", false);
                return;
            }
            let Some(base) = self.unpack_base() else {
                self.toast("unpack into a local directory: the other panel is not one", true);
                return;
            };
            let mut dest = base.join(crate::archive::stem(&e.name));
            if dest.symlink_metadata().is_ok() {
                dest = ops::free_name(&dest);
            }
            if let Err(err) = std::fs::create_dir_all(&dest) {
                self.toast(format!("{}: {err}", dest.display()), true);
                return;
            }
            self.remote_file_action(AfterFetch::Extract(dest));
            return;
        }
        if self.p().is_trash() || crate::archive::format(&e.name).is_none() {
            self.toast("not an archive", false);
            return;
        }
        let Some(src) = self.p().current_path() else { return };
        let Some(base) = self.unpack_base() else {
            return;
        };
        let mut dest = base.join(crate::archive::stem(&e.name));
        if dest.symlink_metadata().is_ok() {
            dest = ops::free_name(&dest);
        }
        if let Err(err) = std::fs::create_dir_all(&dest) {
            self.toast(format!("{}: {err}", dest.display()), true);
            return;
        }
        match crate::archive::extract_cmd(&src, &dest) {
            Some(cmd) => self.start_command(JobKind::Extract, cmd, e.name.clone(), Some(dest)),
            None => self.toast("not an archive", false),
        }
    }

    /// Alt-z: pack the marked entries (or the one under the cursor) into an archive here.
    fn compress(&mut self) {
        if self.p().is_trash() {
            return;
        }
        let Some(dir) = self.p().dir().map(Path::to_path_buf) else { return };
        let names: Vec<String> = self.p().targets().iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).collect();
        if names.is_empty() {
            return;
        }
        let default = if names.len() == 1 {
            format!("{}.tar.gz", names[0])
        } else {
            format!("{}.tar.gz", dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into()))
        };
        self.input("Archive name (.tar.gz .tar.xz .tar.zst .zip .7z ...)", &default, InputAction::Compress(dir, names));
    }

    /// F2 with several marked: edit their names in the editor, one per line; the changed ones are renamed
    /// (through temporary names, so swapping two names works).
    fn bulk_rename(&mut self, term: &mut Term) -> std::io::Result<()> {
        let Some(dir) = self.p().dir().map(Path::to_path_buf) else {
            return Ok(());
        };
        let names: Vec<String> = self.p().entries.iter().filter(|e| self.p().marked.contains(&e.name)).map(|e| e.name.clone()).collect();
        if names.iter().any(|n| n.contains('\n')) {
            self.toast("a name with a newline cannot be edited as a line", true);
            return Ok(());
        }
        let tmp = lvim_fuzzy_ui::util::scratch().join("rename.txt");
        let _ = std::fs::remove_file(&tmp);
        lvim_fuzzy_ui::util::write_new(&tmp, (names.join("\n") + "\n").as_bytes())?;
        self.edit(term, &tmp)?;
        let text = std::fs::read_to_string(&tmp).unwrap_or_default();
        let _ = std::fs::remove_file(&tmp);
        let new: Vec<String> = text.lines().map(str::to_string).collect();
        if new.len() != names.len() {
            self.toast(format!("{} names for {} entries: nothing renamed", new.len(), names.len()), true);
            return Ok(());
        }
        let pairs: Vec<(String, String)> = names.into_iter().zip(new).filter(|(a, b)| a != b && !b.trim().is_empty()).collect();
        // a target that exists and is not itself being renamed away is a conflict: stop before anything
        let leaving: std::collections::HashSet<&String> = pairs.iter().map(|(a, _)| a).collect();
        let clash: Vec<String> =
            pairs.iter().filter(|(_, b)| dir.join(b).symlink_metadata().is_ok() && !leaving.contains(b)).map(|(_, b)| format!("{b} exists")).collect();
        if !clash.is_empty() {
            self.dialog = Some(Dialog::Message { title: "Nothing renamed".into(), lines: clash });
            return Ok(());
        }
        let mut undo = Vec::new();
        let mut errs = Vec::new();
        let mut staged = Vec::new();
        for (i, (a, b)) in pairs.iter().enumerate() {
            let t = dir.join(format!(".lvc-rename-{}-{i}", std::process::id()));
            match std::fs::rename(dir.join(a), &t) {
                Ok(()) => staged.push((t, a, b)),
                Err(e) => errs.push(format!("{a}: {e}")),
            }
        }
        for (t, a, b) in staged {
            match std::fs::rename(&t, dir.join(b)) {
                Ok(()) => undo.push(ops::Undo::Moved { from: dir.join(a), to: dir.join(b) }),
                Err(e) => {
                    let _ = std::fs::rename(&t, dir.join(a));
                    errs.push(format!("{a} → {b}: {e}"));
                }
            }
        }
        if !undo.is_empty() {
            self.redo.clear();
            self.undo.push(undo);
        }
        self.after_trash_op(pairs.len() - errs.len(), errs, "renamed");
        Ok(())
    }

    /// Enter on an entry: a directory is entered; a file opens (the `[open]` command for its extension,
    /// the editor for text, else xdg-open).
    /// `--chooser-file`: the marked items, or the file under the cursor, are written to the file (a path on a line)
    /// and lvc quits. A directory with no marks is entered as always. Returns whether it chose.
    fn choose(&mut self) -> bool {
        let Some(out) = self.chooser.clone() else { return false };
        let paths = if self.p().marked.is_empty() {
            match self.p().current() {
                Some(e) if !e.is_dir() && !e.is_parent() => self.p().current_path().into_iter().collect(),
                _ => Vec::new(),
            }
        } else {
            self.p().targets()
        };
        if paths.is_empty() {
            return false;
        }
        let text: String = paths.iter().map(|p| format!("{}\n", p.display())).collect();
        match std::fs::write(&out, text) {
            Ok(()) => self.quit = true,
            Err(e) => self.toast(format!("{}: {e}", out.display()), true),
        }
        true
    }

    pub fn set_chooser(&mut self, file: PathBuf, keep_tabs: bool) {
        self.chooser = Some(file);
        self.keep_tabs = keep_tabs;
    }

    fn open_current(&mut self, term: &mut Term) -> std::io::Result<()> {
        if self.p().is_trash() {
            return Ok(());
        }
        if self.choose() {
            return Ok(());
        }
        let Some(e) = self.p().current().cloned() else {
            return Ok(());
        };
        if e.is_dir() {
            self.pm().enter();
            return Ok(());
        }
        if self.p().remote().is_some() {
            let archive = crate::archive::format(&e.name).is_some();
            // `enter = "download"` (the default): the file goes to the folder of the other panel, as a double click in FileZilla
            let download = self.remote_client().config()["enter"].as_str().unwrap_or("download") == "download";
            if download && !archive && self.other().dir().is_some() {
                self.remote_copy_move(false);
                return Ok(());
            }
            // else its copy is downloaded into the cache first (an archive is entered, the rest is opened)
            self.remote_file_action(if archive { AfterFetch::Archive } else { AfterFetch::Open });
            return Ok(());
        }
        let Some(path) = self.p().current_path() else {
            return Ok(());
        };
        // an archive is entered as a directory
        if crate::archive::format(&e.name).is_some() {
            self.enter_archive(path);
            return Ok(());
        }
        // what the open plugin says (the one rule lfz and the Neovim picker use too): a program, run detached, or
        // the editor; a program that is not installed is said and nothing is opened
        self.open_file(term, path)
    }

    /// Enter an archive as a directory: it is unpacked once into the cache (`~/.cache/lvim-commander/arc/<key>/x`, the
    /// key from its path, size and time) and the panel shows that; `h` at the top comes back out. What is changed
    /// there is not written back to the archive.
    fn enter_archive(&mut self, path: PathBuf) {
        use std::hash::{Hash, Hasher};
        use std::os::unix::fs::MetadataExt;
        let Ok(md) = std::fs::metadata(&path) else { return };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&path, md.len(), md.mtime(), md.mtime_nsec()).hash(&mut h);
        let key_dir = arc_cache().join(format!("{:016x}", h.finish()));
        let root = key_dir.join("x");
        let (tab, panel) = (self.tab, self.active);
        if key_dir.join("done").exists() {
            self.panels[panel].enter_archive(path, root);
            self.pv_follow();
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&root) {
            self.toast(format!("{}: {e}", root.display()), true);
            return;
        }
        let Some(cmd) = crate::archive::extract_cmd(&path, &root) else {
            self.toast("not an archive", false);
            return;
        };
        let label = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.arc_enter = Some(ArcEnter { job: self.next_job, tab, panel, archive: path, root });
        self.start_command(JobKind::Extract, cmd, label, None);
    }

    fn edit_current(&mut self, term: &mut Term) -> std::io::Result<()> {
        // a file, or a directory (the editor opens it: nvim shows its file browser); `..` = this directory
        if self.p().is_trash() {
            return Ok(());
        }
        if let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) {
            // the copy is edited, and goes back when it changed
            if let Some(e) = self.p().current().cloned().filter(|e| !e.is_parent() && !e.is_dir())
                && let Some(rpath) = self.p().remote_path_of(&e)
            {
                self.remote_file_action(AfterFetch::Edit(remote, rpath));
            }
            return Ok(());
        }
        let path = match self.p().current() {
            Some(e) if e.is_parent() => self.p().dir().map(Path::to_path_buf),
            Some(_) => self.p().current_path(),
            None => self.p().dir().map(Path::to_path_buf),
        };
        if let Some(p) = path {
            self.edit(term, &p)?;
        }
        Ok(())
    }

    fn edit(&mut self, term: &mut Term, path: &Path) -> std::io::Result<()> {
        let words = lvim_fuzzy_ui::util::shell_words(&self.cfg.editor).unwrap_or_else(|_| vec!["nvim".into()]);
        let Some((prog, args)) = words.split_first() else {
            return Ok(());
        };
        term.suspend()?;
        let r = std::process::Command::new(prog)
            .args(args)
            .arg(path)
            .current_dir(if path.is_dir() { path } else { path.parent().unwrap_or(Path::new("/")) })
            .status();
        term.resume()?;
        if let Err(e) = r {
            self.toast(format!("{prog}: {e}"), true);
        }
        for p in &mut self.panels {
            p.reload();
        }
        Ok(())
    }

    /// Download a remote file into the cache (a job: it shows in the operations) and do `then` with the copy when it is there.
    fn start_fetch(&mut self, key: (String, String, u64, i64), cache: PathBuf, then: AfterFetch) {
        let (remote, rpath) = (key.0.as_str(), key.1.as_str());
        if self.fetching.contains(&cache) {
            return;
        }
        let part = PathBuf::from(format!("{}.part", cache.display()));
        let q = |p: &Path| lvim_fuzzy_plugin::types::quote(&p.to_string_lossy());
        let steps = vec![vec!["get".to_string(), remote.to_string(), rpath.to_string(), part.to_string_lossy().into_owned()]];
        let label = rpath.rsplit('/').next().unwrap_or("").to_string();
        let mv = format!("mv -f -- {} {}", q(&part), q(&cache));
        if let Some(id) = self.remote_job(JobKind::Copy, label, steps, Some(mv)) {
            self.fetching.insert(cache.clone());
            self.fetch_jobs.insert(id, Fetch { cache, key, then });
        }
    }

    /// The local copy of the remote file under the cursor, started downloading when it is not there (and small enough for
    /// the quick view); `fetch`: whether to start a download at all.
    fn remote_copy_of_current(&mut self, fetch: bool) -> Option<PathBuf> {
        let (remote, _) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string()))?;
        let e = self.p().current().cloned().filter(|e| !e.is_parent() && !e.is_dir())?;
        let rpath = self.p().remote_path_of(&e)?;
        let key = (remote.clone(), rpath.clone(), e.size, e.mtime);
        // where the plugin keeps the copy: asked once per file (a call the plugin answers from its own rules)
        let memo = self.cache_memo.borrow().get(&key).cloned();
        let cache = match memo {
            Some(c) => c,
            None => {
                let v = self
                    .remote_client()
                    .ask(
                        "cache_file",
                        serde_json::json!({"remote": remote, "path": rpath, "size": e.size, "mtime": e.mtime}),
                        std::time::Duration::from_secs(5),
                    )
                    .ok()?;
                let c = PathBuf::from(v["path"].as_str()?);
                self.cache_memo.borrow_mut().insert(key.clone(), c.clone());
                c
            }
        };
        if cache.exists() {
            return Some(cache);
        }
        let limit = self.remote_client().config()["preview"].as_u64().unwrap_or(8) << 20;
        if fetch && e.size <= limit && !self.fetch_failed.contains_key(&key) {
            self.start_fetch(key, cache, AfterFetch::Preview);
        }
        None
    }

    /// The path the quick view and the preview follow: the file under the cursor — for a remote file, its copy in the cache.
    fn pcur(&mut self) -> Option<PathBuf> {
        if self.p().remote().is_some() {
            let fetch = self.quick || self.viewer;
            return self.remote_copy_of_current(fetch);
        }
        self.p().current_path()
    }

    /// What waits for a download that is done: open, enter, unpack, edit.
    fn run_after_fetch(&mut self, term: &mut Term) -> std::io::Result<()> {
        for (cache, then) in std::mem::take(&mut self.after_fetch) {
            match then {
                AfterFetch::Preview => {}
                AfterFetch::Open => {
                    let shown = fsx::tilde(&cache);
                    self.open_file(term, cache)?;
                    if self.toasts.is_empty() {
                        self.toast(format!("opened — the copy is {shown}"), false);
                    }
                }
                AfterFetch::Archive => self.enter_archive(cache),
                AfterFetch::Extract(dest) => match crate::archive::extract_cmd(&cache, &dest) {
                    Some(cmd) => {
                        self.start_command(JobKind::Extract, cmd, cache.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), Some(dest))
                    }
                    None => self.toast("not an archive", false),
                },
                AfterFetch::Edit(remote, rpath) => {
                    let sig = |p: &Path| std::fs::metadata(p).map(|m| (m.len(), m.modified().ok())).ok();
                    let before = sig(&cache);
                    self.edit(term, &cache)?;
                    if sig(&cache) != before {
                        // changed: it goes back (the cached copy is the new one: it is kept under the old key, which the next listing replaces)
                        let steps = vec![vec!["put".to_string(), remote, rpath.clone(), cache.to_string_lossy().into_owned()]];
                        self.remote_job(JobKind::Copy, format!("{} (saved)", rpath.rsplit('/').next().unwrap_or("")), steps, None);
                    }
                }
            }
        }
        Ok(())
    }

    /// `aO`: the programs the file under the cursor can be opened with (the open plugin's list), the one that opens it now first.
    fn open_with(&mut self) {
        let Some(path) = self.pcur().filter(|p| !p.is_dir()) else {
            self.toast("choose a file", true);
            return;
        };
        if self.p().remote().is_some() {
            self.toast("a file on another computer: open it with Enter (it is downloaded first)", true);
            return;
        }
        let answer = self
            .plug
            .ask("open", &path, serde_json::json!({"host": "lvim-fuzzy-commander", "want": "choices"}), Duration::from_secs(5))
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string()));
        let v = match answer {
            Ok(v) => v[0].clone(),
            Err(e) => return self.toast(e, true),
        };
        if v["op"] != "choices" {
            return self.toast("the open plugin has no list of programs (update lvim-fuzzy-plugin-open)", true);
        }
        let ext = v["ext"].as_str().unwrap_or("").to_string();
        let (mut items, mut cells) = (Vec::new(), Vec::new());
        for it in v["items"].as_array().into_iter().flatten() {
            let label = it["label"].as_str().unwrap_or("?").to_string();
            let command = it["command"].as_str().map(str::to_string);
            let default = it["default"] == true;
            let shown = command.clone().unwrap_or_else(|| "lvc's editor".into());
            cells.push(vec![
                (if default { "★" } else { " " }.into(), "yellow".into()),
                (label.clone(), if default { "yellow" } else { "teal" }.into()),
                (shown.clone(), "blue".into()),
            ]);
            items.push((
                format!("{label} {shown}"),
                MenuItem::OpenWith { path: path.clone(), engine: it["engine"].as_str().unwrap_or("").to_string(), label, command },
            ));
        }
        if items.is_empty() {
            return self.toast("no program found for this file", true);
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let title = if ext.is_empty() { format!("Open {name} with") } else { format!("Open {name} with  ·  d = the default for .{ext}") };
        self.dialog = Some(Dialog::Pick { title, items, cells, query: String::new(), sel: 0, typing: false });
    }

    /// `d` in the `aO` list: the program becomes the default for the file's extension, written by the open plugin into the shared
    /// override file (`lvim-fuzzy-plugin-open.toml`, its comments kept); the plugin is set up again with it at once.
    fn set_open_default(&mut self, path: &Path, engine: &str, label: &str, command: Option<&str>) {
        const PLUGIN: &str = "lvim-fuzzy-plugin-open";
        let dir = crate::config::plugins_dir();
        let file = dir.join(format!("{PLUGIN}.toml"));
        let extra = serde_json::json!({
            "host": "lvim-fuzzy-commander", "want": "set_default", "engine": engine, "command": command, "override": file,
        });
        let answer = self
            .plug
            .ask("open", path, extra, Duration::from_secs(5))
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).map_err(|e| e.to_string()));
        match answer {
            Ok(v) if v[0]["op"] == "done" => {
                let own = self.cfg.plugins.get(PLUGIN).and_then(|v| v.as_table()).cloned().unwrap_or_default();
                if let Err(e) = self.plug.host_mut().configure(PLUGIN, &dir, &own) {
                    return self.toast(e, true);
                }
                let what = path.extension().map(|e| format!(".{} files", e.to_string_lossy().to_lowercase())).unwrap_or_else(|| "this file".into());
                self.toast(format!("{label} opens {what} now (written in {})", fsx::tilde(&file)), false);
            }
            Ok(_) => self.toast("the open plugin did not write the default (update lvim-fuzzy-plugin-open)", true),
            Err(e) => self.toast(e, true),
        }
    }

    /// Open a local file as Enter does: the open plugin's decision.
    fn open_file(&mut self, term: &mut Term, path: PathBuf) -> std::io::Result<()> {
        // the ONE plugin host of lvc answers this and the previews (`ask` keeps the previews' answers for the next poll)
        let answer = self
            .plug
            .ask("open", &path, serde_json::json!({"host": "lvim-fuzzy-commander"}), Duration::from_secs(5))
            .and_then(|t| lvim_fuzzy_ui::open::parse(&t));
        match answer {
            Ok(lvim_fuzzy_ui::open::Open::Exec(line)) => self.run_detached(&line),
            Ok(lvim_fuzzy_ui::open::Open::Editor) => self.edit(term, &path)?,
            Ok(lvim_fuzzy_ui::open::Open::Missing(m)) => self.toast(m.join("; "), true),
            Ok(lvim_fuzzy_ui::open::Open::Pass) => self.toast(format!("no open plugin has an answer for {}", path.display()), true),
            Err(e) => self.toast(e, true),
        }
        Ok(())
    }

    /// Enter / `oe` / `ae` on a remote file: the copy is downloaded first, then `then`.
    fn remote_file_action(&mut self, then: AfterFetch) {
        let Some((remote, _)) = self.p().remote().map(|(r, p)| (r.to_string(), p.to_string())) else { return };
        let Some(e) = self.p().current().cloned().filter(|e| !e.is_parent() && !e.is_dir()) else { return };
        let Some(rpath) = self.p().remote_path_of(&e) else { return };
        let key = (remote.clone(), rpath.clone(), e.size, e.mtime);
        let cached = self.cache_memo.borrow().get(&key).cloned();
        let cache = match cached {
            Some(c) => c,
            None => match self.remote_client().ask(
                "cache_file",
                serde_json::json!({"remote": remote, "path": rpath, "size": e.size, "mtime": e.mtime}),
                std::time::Duration::from_secs(5),
            ) {
                Ok(v) => {
                    let c = PathBuf::from(v["path"].as_str().unwrap_or_default());
                    self.cache_memo.borrow_mut().insert(key.clone(), c.clone());
                    c
                }
                Err(e) => {
                    self.toast(format!("remote: {e}"), true);
                    return;
                }
            },
        };
        self.fetch_failed.remove(&key);
        if cache.exists() {
            self.after_fetch.push((cache, then));
        } else {
            let name = rpath.rsplit('/').next().unwrap_or("").to_string();
            self.toast(
                format!(
                    "downloading {name} into the cache ({}); `oc` copies it to the other panel instead",
                    fsx::tilde(cache.parent().unwrap_or(Path::new("/")))
                ),
                false,
            );
            self.start_fetch(key, cache, then);
        }
    }

    /// A GUI program (an image viewer, xdg-open): detached from the terminal and from lvc.
    fn run_detached(&mut self, line: &str) {
        if let Err(e) = lvim_fuzzy_ui::open::spawn_detached(line) {
            self.toast(format!("cannot open: {e}"), true);
        }
    }

    /// Alt-f / Alt-g: the lvim-fuzzy finder (files / live grep) from this directory; the panel goes to
    /// the chosen result, the cursor on it.
    fn find(&mut self, term: &mut Term, grep: bool) -> std::io::Result<()> {
        let Some(dir) = self.p().dir().map(Path::to_path_buf) else {
            return Ok(());
        };
        // the finder draws over this very screen (it is told to keep it): nothing flashes, the icons stay
        term.suspend_in_place()?;
        let out = std::process::Command::new("lvim-fuzzy-cli")
            .arg(if grep { "grep" } else { "files" })
            .current_dir(&dir)
            .env("LVIM_FUZZY_KEEP_SCREEN", "1")
            .stdin(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .output();
        term.resume_in_place()?;
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                self.toast(format!("lvim-fuzzy-cli: {e}"), true);
                return Ok(());
            }
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(line) = text.lines().next().filter(|l| !l.is_empty()) else {
            return Ok(());
        };
        // a grep result is `path:line:col:text`; a file is the path
        let raw = if grep { line.split(':').next().unwrap_or(line) } else { line };
        let p = {
            let r = PathBuf::from(raw);
            if r.is_absolute() { r } else { dir.join(r) }
        };
        let (target_dir, name) =
            if p.is_dir() { (p, None) } else { (p.parent().map(Path::to_path_buf).unwrap_or(dir), p.file_name().map(|n| n.to_string_lossy().into_owned())) };
        self.pm().go(Place::Dir(target_dir));
        if let Some(n) = name {
            self.pm().select_name(&n);
        }
        Ok(())
    }

    // ── mouse ───────────────────────────────────────────────────────────────────────────────────────

    fn mouse(&mut self, m: crossterm::event::MouseEvent, term: &mut Term) -> std::io::Result<()> {
        if self.dialog.is_some() {
            return Ok(());
        }
        // on a tab's name on the title bar: a click goes to it, a middle click closes it, a right click renames it
        if m.row == 0 && matches!(m.kind, MouseEventKind::Down(MouseButton::Left | MouseButton::Middle | MouseButton::Right)) {
            let hit = self.tab_btns.borrow().iter().find(|(a, b, _)| m.column >= *a && m.column < *b).map(|t| t.2);
            if let Some(i) = hit {
                match m.kind {
                    MouseEventKind::Down(MouseButton::Middle) => self.close_tab_at(i),
                    MouseEventKind::Down(MouseButton::Right) => {
                        self.go_tab(i);
                        self.rename_tab();
                    }
                    _ => self.go_tab(i),
                }
            }
            return Ok(());
        }
        // a click on a button of the bottom bar presses it
        if matches!(m.kind, MouseEventKind::Down(MouseButton::Left))
            && m.row == self.footer_y
            && let Some(&(_, _, n)) = self.footer_btns.iter().find(|(a, b, _)| m.column >= *a && m.column < *b)
        {
            self.footer_focus = None;
            match n {
                '\u{2039}' => self.footer_scroll(-1),
                '\u{203a}' => self.footer_scroll(1),
                _ => {
                    let code = if n == '\u{1b}' { KeyCode::Esc } else { KeyCode::Char(n) };
                    let r = self.key(KeyEvent::new(code, KeyModifiers::NONE), term);
                    // pressed with the mouse: a group of buttons it opened keeps the focus on the bar
                    if self.group.is_some() {
                        self.footer_focus = Some(0);
                    }
                    return r;
                }
            }
            return Ok(());
        }
        if m.row == self.footer_y && matches!(m.kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollRight) {
            self.footer_scroll(1);
            return Ok(());
        }
        if m.row == self.footer_y && matches!(m.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft) {
            self.footer_scroll(-1);
            return Ok(());
        }
        // the line between the panels: dragged with the left button
        let two = !self.viewer && !self.zoom;
        let wide = self.term_cols.max(1);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left)
                if two && m.row > 0 && m.row < self.footer_y && m.column + 1 >= self.split_x && m.column <= self.split_x + 1 =>
            {
                self.drag_split = true;
                return Ok(());
            }
            MouseEventKind::Drag(MouseButton::Left) if self.drag_split => {
                self.split = ((m.column as u32 * 100 / wide as u32) as u16).clamp(15, 85);
                return Ok(());
            }
            MouseEventKind::Up(MouseButton::Left) if self.drag_split => {
                self.drag_split = false;
                // saved once, when the button goes up — not on every move of the drag
                self.save_state();
                return Ok(());
            }
            _ => {}
        }
        let hit = |r: &Rect| m.column >= r.x && m.column < r.x + r.w && m.row >= r.y && m.row < r.y + r.h;
        let Some(i) = (0..2).find(|&i| hit(&self.list_rects[i])) else {
            return Ok(());
        };
        match m.kind {
            MouseEventKind::ScrollDown => self.panels[i].move_by(3),
            MouseEventKind::ScrollUp => self.panels[i].move_by(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                self.active = i;
                let row = self.panels[i].offset + (m.row - self.list_rects[i].y) as usize;
                if row < self.panels[i].shown.len() {
                    let double = self.last_click.is_some_and(|(t, pi, r)| pi == i && r == row && t.elapsed() < Duration::from_millis(400));
                    self.panels[i].cursor = row;
                    self.last_click = Some((Instant::now(), i, row));
                    if double {
                        self.pm().enter();
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    // ── drawing ─────────────────────────────────────────────────────────────────────────────────────
}

const HELP_KEYS: &[(&str, &str)] = &[
    ("Tab · Ctrl-h · Ctrl-l", "the other panel · the left · the right"),
    ("j k · gg G · ↑ ↓ PgUp PgDn Home End", "move · top / bottom"),
    ("l · Enter · →", "enter a directory or an archive (unpacked into the cache; h at its top comes out) · open a file"),
    ("h · Backspace · ←", "up one directory"),
    ("Ctrl-f · /", "input mode: typing filters (fuzzy); Enter / Esc back"),
    ("Space · Insert", "mark and move down"),
    ("V", "visual mode: the rows from here to the cursor are marked as you move; Esc or V ends it (the marks stay)"),
    (".", "hidden files"),
    ("J · K", "the quick view: next / previous page (PDF, documents) or point of a video; else scroll 3 lines"),
    ("Ctrl-e · Ctrl-y", "scroll the quick view one line"),
    ("Esc", "clear the query, then the marks"),
    (
        "o …",
        "operations: c copy · m move (to the other panel; the target can be edited and end in a rename mask: *.md = the name without its last extension + .md, old_** = old_ + the whole name) · r refresh · R rename the tab · N rename (several marked: all in the editor) · n new (a directory when the name ends in /) · e edit · d trash · D delete for good · o the menu · t the running operations (they run side by side; x cancels one)",
    ),
    ("Delete", "to the trash (config: delete = \"direct\")"),
    ("Ctrl-c q", "quit"),
    ("Ctrl-j", "onto the F-key buttons: h / l choose, Enter presses, Ctrl-k / Esc back"),
    ("t …", "tabs: N new · n / p next / previous · d close · e rename · < > move · i other lvc · 1-9 go to"),
    ("m …", "marks: a all · * invert · + / - mark / unmark by glob"),
    (
        "a …",
        "actions: z compress · e extract · m mode · o owner · L symlinks · x run a command in the shell (also `:`: the command line over the buttons; Tab completes, Up / Down recall) · u undo · s the shell under the panels (also Ctrl-o; Ctrl-o again comes back) · r restore (trash) · q quit",
    ),
    ("y …", "yank: y copy the files to the buffer · x cut them · p path(s) · n name(s) · d the panel's directory (text, to the clipboard)"),
    (
        "p …",
        "paste the buffer: p here · o other panel · c as copies · r with a new name / mask · l symbolic links · h hard links · m the clipboard's paths · v what is in it · d empty it",
    ),
    ("f …", "find: f files · g grep (lvim-fuzzy)"),
    (
        "b …",
        "bookmarks: a keep this place · l the list of what you kept (Enter go · o other panel · d delete · r rename) · d choose one to delete · r choose one to rename",
    ),
    (
        "g …",
        "go: gg top · G back to this machine from a remote · c directory · t the trash · [ ] back / forward · o i dir → other panel · ? this help (the bar scrolls with ← → when it is longer than the screen)",
    ),
    (
        "v …",
        "view: v quick view · i info · d compare the panels · b synchronized browsing · c columns · l long · h hidden · s sort · S reverse · w swap panels · r reload · H hints",
    ),
    ("hjkl · / · Space · .", "move · search · mark · hidden files"),
    ("Ctrl-d · Ctrl-u", "half a page down / up (the quick view when it is open)"),
    ("u · R", "undo the last operation · redo what was undone (vi)"),
    ("Esc", "leave a group; clear the query, then the marks"),
];

#[derive(Clone, Copy)]
enum PathPart {
    Full,
    Name,
    Dir,
}

/// Also into the desktop clipboard where a tool for it is there (OSC 52 does not reach every terminal).
fn clipboard_tools(text: &str) {
    use std::io::Write;
    let cmd: Option<(&str, &[&str])> = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Some(("wl-copy", &[]))
    } else if std::env::var_os("DISPLAY").is_some() {
        Some(("xclip", &["-selection", "clipboard"]))
    } else {
        None
    };
    if let Some((prog, args)) = cmd
        && let Ok(mut child) = std::process::Command::new(prog)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    {
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(text.as_bytes());
        }
        // wl-copy / xclip stay to serve the clipboard; not waited for
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// The files themselves into the desktop clipboard as a `text/uri-list` (what a browser or a file manager takes to be copied files).
fn clipboard_files(paths: &[PathBuf]) {
    use std::io::Write;
    let list: String = paths.iter().map(|p| format!("file://{}\r\n", uri_encode(&p.to_string_lossy()))).collect();
    let cmd: Option<(&str, &[&str])> = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Some(("wl-copy", &["--type", "text/uri-list"]))
    } else if std::env::var_os("DISPLAY").is_some() {
        Some(("xclip", &["-selection", "clipboard", "-t", "text/uri-list"]))
    } else {
        None
    };
    if let Some((prog, args)) = cmd
        && let Ok(mut child) = std::process::Command::new(prog)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    {
        if let Some(mut i) = child.stdin.take() {
            let _ = i.write_all(list.as_bytes());
        }
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// A path as the part of a `file://` URI: everything but letters, digits and `-._~/` is `%XX`.
fn uri_encode(p: &str) -> String {
    p.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The other way: `%XX` back to the byte.
fn uri_decode(u: &str) -> String {
    let b = u.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&u[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn symlink_title(n: usize, relative: bool) -> String {
    let kind = if relative { "relative" } else { "absolute" };
    if n == 1 {
        format!("Symlink in the other panel ({kind}; Tab: switch)")
    } else {
        format!("{n} symlinks in the other panel, named as the targets ({kind}; Tab: switch)")
    }
}

/// `to` as a path relative to the directory `from` (`../lib/x` style).
fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from = std::path::absolute(from).unwrap_or_else(|_| from.to_path_buf());
    let to = std::path::absolute(to).unwrap_or_else(|_| to.to_path_buf());
    let a: Vec<_> = from.components().collect();
    let b: Vec<_> = to.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut out = PathBuf::new();
    for _ in common..a.len() {
        out.push("..");
    }
    for c in &b[common..] {
        out.push(c);
    }
    out
}

/// A tab that is not the current one.
/// A text shown by the viewer (see `App::view_text`).
struct ViewText {
    title: String,
    lines: Vec<String>,
    /// What a plugin gave (`text` instruction): coloured pieces per line (or none), diff colouring, the lines `]` / `[` move among and the lit one,
    /// the keys, and who to call with them.
    spans: Vec<Vec<(String, String)>>,
    diff_style: bool,
    anchors: Vec<usize>,
    cur: usize,
    keys: Vec<crate::plugins::ItemKey>,
    from: Option<PluginCall>,
}

struct TabState {
    panels: [Panel; 2],
    active: usize,
    quick: bool,
    zoom: bool,
    viewer: bool,
}

use lvim_fuzzy_commander_core::fsx::{DirCounts, dir_count};
use lvim_fuzzy_commander_core::look;

/// A job whose every report (progress, a question, the end) also wakes the UI at once.
fn wake_on(job: ops::Job, wake: Sender<()>) -> ops::Job {
    let ops::Job { kind, rx: from, cancel } = job;
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for r in from {
            if tx.send(r).is_err() {
                return;
            }
            let _ = wake.send(());
        }
    });
    ops::Job { kind, rx, cancel }
}

/// A key as the bar shows it: `f5` → F5, `shift-f8` → S-F8, `ctrl-c x` → C-c x, `alt-x` → A-x.
fn key_label(text: &str) -> String {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("C-c ") {
        return format!("C-c {rest}");
    }
    let lower = t.to_ascii_lowercase();
    let mut out = String::new();
    let mut rest = lower.as_str();
    loop {
        if let Some(r) = rest.strip_prefix("ctrl-") {
            out.push_str("C-");
            rest = r;
        } else if let Some(r) = rest.strip_prefix("alt-") {
            out.push_str("A-");
            rest = r;
        } else if let Some(r) = rest.strip_prefix("shift-") {
            out.push_str("S-");
            rest = r;
        } else {
            break;
        }
    }
    if rest.starts_with('f') && rest[1..].parse::<u8>().is_ok() {
        out.push_str(&rest.to_ascii_uppercase());
    } else {
        out.push_str(rest);
    }
    out
}

/// Where unpacked archives live while they are entered.
pub fn arc_cache() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| fsx::home().join(".cache")).join("lvim-commander/arc")
}

/// Unpacked archives not used for two weeks go (a thread at start).
pub fn prune_arcs() {
    let Ok(rd) = std::fs::read_dir(arc_cache()) else { return };
    let limit = std::time::Duration::from_secs(14 * 86_400);
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > limit);
        if old && e.path().starts_with(arc_cache()) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The path bar's three styles (the bar, the name's chip, the directory); on the active panel the whole bar takes the icon's background.
fn bar_styles(l: &Look, active: bool) -> (Style, Style, Style) {
    use crossterm::style::Attribute;
    if !active {
        return (l.file_bar, l.file_name, l.file_dir);
    }
    // the active panel: the background under the icon (the name's chip) becomes the background of the whole bar, so the icon, the name, the
    // path and the info at the right end stand on one tone; the path and the info in bold
    let mut a = l.file_dir.attrs;
    a.set(Attribute::Bold);
    let bar = Style { bg: l.file_name.bg.or(l.file_bar.bg), ..l.file_bar };
    let dir = Style { bg: l.file_name.bg.or(l.file_dir.bg), attrs: a, ..l.file_dir };
    (bar, l.file_name, dir)
}

/// The word at the left of the title bar (FILES, REMOTE …): lit like a chosen button of the bottom bar (full background, the colours turned
/// over), in the bar's own hue.
fn title_word(_l: &Look, bar: &Style) -> Style {
    use crossterm::style::Attribute;
    let mut a = bar.attrs;
    a.set(Attribute::Bold);
    // as a chosen button of the bottom bar: the bar's colour is the background now, the bar's own background the text
    // (a terminal palette that puts both on the same colour gets black text)
    let fg = if bar.bg == bar.fg { Some(crossterm::style::Color::Black) } else { bar.bg };
    Style { fg, bg: bar.fg, attrs: a, ..*bar }
}

/// The items of a list that a search matches: every word of the query is in the label (case does not matter); all of them for no query.
fn pick_filter(items: &[(String, MenuItem)], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    items
        .iter()
        .enumerate()
        .filter(|(_, (label, _))| {
            let l = label.to_lowercase();
            words.iter().all(|w| l.contains(w))
        })
        .map(|(i, _)| i)
        .collect()
}

/// What a path is when it is not a file or a folder to read: a character or a block device, a named pipe, a socket (following a link).
fn special_kind(p: &Path) -> Option<&'static str> {
    use std::os::unix::fs::FileTypeExt;
    let t = std::fs::metadata(p).ok()?.file_type();
    if t.is_char_device() {
        Some("character device")
    } else if t.is_block_device() {
        Some("block device")
    } else if t.is_fifo() {
        Some("named pipe")
    } else if t.is_socket() {
        Some("socket")
    } else {
        None
    }
}

/// A path without a slash at the end (`/` stays).
fn norm_path(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() { "/".into() } else { t.into() }
}

/// One cell of a row's columns: a text in one style, or pieces each in its own.
struct Cell {
    key: String,
    text: String,
    st: Style,
    segs: Option<Vec<(String, Style)>>,
}

impl Cell {
    fn text(key: &str, text: String, st: Style) -> Cell {
        Cell { key: key.to_string(), text, st, segs: None }
    }

    fn segs(key: &str, segs: Vec<(String, Style)>) -> Cell {
        Cell { key: key.to_string(), text: segs.iter().map(|(t, _)| t.as_str()).collect(), st: Style::default(), segs: Some(segs) }
    }

    fn width(&self) -> u16 {
        str_width(&self.text) as u16
    }
}

/// The pieces plugins wrote in the path bar for the folder a panel shows, each in its colour (`"red bold"`: a colour of the theme, then
/// attributes). The text of each piece starts with a space.
fn plugin_bar(l: &Look, p: &Panel, bar: &Style) -> Vec<(String, Style)> {
    let Some(key) = p.place_key() else { return Vec::new() };
    let mut ids: Vec<&String> = p.plugin_bars.keys().collect();
    ids.sort();
    let mut v: Vec<(String, Style)> = Vec::new();
    for id in ids {
        let (k, segs) = &p.plugin_bars[id];
        if *k != key || segs.is_empty() {
            continue;
        }
        for (text, colour) in segs {
            let mut st = *bar;
            let mut parts = colour.split_whitespace();
            if let Some(c) = parts.next().filter(|c| *c != "bold") {
                st = tint(l, c, *bar, bar.bg);
            }
            if colour.split_whitespace().any(|w| w == "bold") {
                st.attrs = crossterm::style::Attributes::from(Attribute::Bold);
            }
            v.push((text.clone(), st));
        }
        v.push((" ".into(), *bar));
    }
    v
}

/// The gap between two buttons of a bar as thin as a cell allows: a one-eighth block in the bar's colour over the next button's own,
/// so what is seen is a hairline, not a blank cell. Returns the x after it.
fn hairline(cv: &mut Canvas, x: u16, y: u16, bar_bg: Option<crossterm::style::Color>, next: &Style, limit: u16) -> u16 {
    cv.put(x, y, "▏", Style { fg: bar_bg, bg: next.bg, ..*next }, limit)
}

/// The title bar on a remote: the theme's red, a dark red behind it.
fn red_bar(l: &Look) -> Style {
    use crossterm::style::Color;
    match l.theme.color("red") {
        // a true colour: the red on a dark red
        Some(Color::Rgb { r, g, b }) => {
            let dark = Color::Rgb { r: (r as f32 * 0.32) as u8, g: (g as f32 * 0.32) as u8, b: (b as f32 * 0.32) as u8 };
            Style { fg: Some(Color::Rgb { r, g, b }), bg: Some(dark), ..l.title }
        }
        // a terminal palette colour: black on red (the same colour on itself would show nothing)
        Some(c) => Style { fg: Some(Color::Black), bg: Some(c), ..l.title },
        None => Style { fg: Some(Color::Black), bg: Some(Color::Red), ..l.title },
    }
}

/// A tab chip on the red bar: the same red, on a lighter dark red than the bar's.
fn red_chip(l: &Look) -> Style {
    use crossterm::style::Color;
    match l.theme.color("red") {
        Some(Color::Rgb { r, g, b }) => {
            let mid = Color::Rgb { r: (r as f32 * 0.5) as u8, g: (g as f32 * 0.5) as u8, b: (b as f32 * 0.5) as u8 };
            Style { fg: Some(Color::Rgb { r, g, b }), bg: Some(mid), ..l.footer_key }
        }
        _ => Style { fg: Some(Color::Red), bg: Some(Color::Black), ..l.footer_key },
    }
}

/// A palette colour of the theme on `bg` (the theme's `fallback` when it has no such colour).
fn tint(l: &Look, name: &str, fallback: Style, bg: Option<crossterm::style::Color>) -> Style {
    Style { fg: l.theme.color(name).or(fallback.fg), bg, ..fallback }
}

/// `drwxr-xr-x` with a colour per meaning: the type, r, w, x, the special bits, and `-` dim.
fn put_mode(cv: &mut Canvas, l: &Look, x: u16, y: u16, mode: &str, base: Style, limit: u16) -> u16 {
    let bg = base.bg;
    let dim = tint(l, "comment", base, bg);
    let mut x = x;
    for (i, ch) in mode.chars().enumerate() {
        // the colours of the letters are the commander core's (the Neovim client reads the same table)
        let st = match look::perm_colour(i, ch) {
            Some(c) if c == look::DIM => dim,
            Some(c) => tint(l, c, base, bg),
            None => base,
        };
        let mut b = [0u8; 4];
        x = cv.put(x, y, ch.encode_utf8(&mut b), st, limit);
    }
    x
}

/// The facts about an entry, each in its own colour: mode, owner:group, size (or DIR), date, link target.
#[allow(clippy::too_many_arguments)]
fn put_facts(cv: &mut Canvas, l: &Look, x: u16, y: u16, e: &fsx::Entry, base: Style, limit: u16, all: bool) -> u16 {
    let bg = base.bg;
    let mut x = cv.put(x, y, " ", base, limit);
    x = put_mode(cv, l, x, y, &fsx::mode_string(e), base, limit);
    x = cv.put(x, y, "  ", base, limit);
    let user = fsx::user_name(e.uid);
    let ust = tint(l, look::owner_colour(e.uid), base, bg);
    x = cv.put(x, y, &user, ust, limit);
    x = cv.put(x, y, ":", tint(l, "comment", base, bg), limit);
    x = cv.put(x, y, &fsx::group_name(e.gid), tint(l, look::GROUP, base, bg), limit);
    if !all {
        return x;
    }
    x = cv.put(x, y, "  ", base, limit);
    if e.is_dir() {
        x = cv.put(x, y, "DIR", tint(l, "blue", base, bg), limit);
    } else {
        x = cv.put(x, y, &fsx::human_size(e.size), tint(l, "cyan", base, bg), limit);
    }
    x = cv.put(x, y, "  ", base, limit);
    x = cv.put(x, y, &fsx::date_string(e.mtime), tint(l, lvim_fuzzy_ui::listview::age_colour(e.mtime), base, bg), limit);
    if let Some(t) = &e.target {
        x = cv.put(x, y, "  → ", tint(l, "comment", base, bg), limit);
        x = cv.put(x, y, t, tint(l, "cyan", base, bg), limit);
    }
    x
}

/// Key hints as the button bar draws them: " key " + " label ", one space apart, centred in [x, limit).
fn hints(cv: &mut Canvas, l: &Look, x: u16, y: u16, limit: u16, keys: &[(&str, &str)]) {
    let total: usize = keys.iter().map(|(k, lab)| str_width(k) + str_width(lab) + 4).sum::<usize>() + keys.len().saturating_sub(1);
    let room = limit.saturating_sub(x) as usize;
    let mut x = x + (room.saturating_sub(total) / 2) as u16;
    for (i, (k, lab)) in keys.iter().enumerate() {
        if i > 0 {
            x = hairline(cv, x, y, l.popup.bg, &l.footer_key, limit);
        }
        x = cv.put(x, y, &format!(" {k} "), l.footer_key, limit);
        x = cv.put(x, y, &format!(" {lab} "), l.footer_label, limit);
    }
}

/// Out of lvc toward `dir` ("left" / "right" / "up" / "down"): at an edge of lvc, the key that has nowhere to go inside it goes
/// to what hosts it. In a Neovim terminal (`$NVIM` names its socket) Neovim leaves terminal mode and moves to the window
/// that way (lvim-winnav when it is there); in Zellij (`$ZELLIJ`) the focus moves to the pane that way. Elsewhere: nothing.
fn leave(dir: &str) {
    let quiet = |c: &mut std::process::Command| {
        let _ = c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    };
    if let Some(sock) = std::env::var_os("NVIM").filter(|v| !v.is_empty()) {
        let wincmd = match dir {
            "left" => "h",
            "right" => "l",
            "up" => "k",
            _ => "j",
        };
        let keys = format!("<C-\\><C-n>:lua local ok, w = pcall(require, 'lvim-winnav'); if ok then w.move('{dir}') else vim.cmd('wincmd {wincmd}') end<CR>");
        quiet(std::process::Command::new("nvim").arg("--server").arg(sock).arg("--remote-send").arg(keys));
    } else if std::env::var_os("ZELLIJ").is_some_and(|v| !v.is_empty()) {
        quiet(std::process::Command::new("zellij").args(["action", "move-focus", dir]));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn devices_pipes_and_sockets_are_not_previewed() {
        assert_eq!(special_kind(Path::new("/dev/null")), Some("character device"));
        assert_eq!(special_kind(Path::new("/")), None);
        assert_eq!(special_kind(Path::new("/etc/hostname")), None);
        assert_eq!(special_kind(Path::new("/nonexistent/x")), None);
    }

    use super::*;

    #[test]
    fn a_path_is_a_file_uri_and_back() {
        for p in ["/home/me/a b.txt", "/tmp/ü/file#1?.md", "/plain/path", "/50%/x"] {
            assert_eq!(uri_decode(&uri_encode(p)), p);
        }
        assert_eq!(uri_encode("/a b"), "/a%20b");
        assert_eq!(uri_decode("/a%20b"), "/a b");
        // a lone % is left as it is
        assert_eq!(uri_decode("/50%"), "/50%");
    }
}
