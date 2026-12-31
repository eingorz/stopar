//! Shortcuts. All of them are also in the command palette or next to a button.

use gpui_kit::{App, KeyBinding, actions};

actions!(
    stopar,
    [
        AddEntry,
        AddGroup,
        Cancel,
        Collapse,
        Confirm,
        Copy,
        Down,
        EditEntry,
        EditValue,
        Expand,
        ExtendDown,
        ExtendUp,
        Filter,
        FindPaths,
        First,
        FocusPointers,
        FocusResults,
        FocusScan,
        FocusTable,
        Last,
        NewScan,
        Next,
        OpenTable,
        PageDown,
        PageUp,
        Palette,
        Previous,
        Processes,
        Quit,
        Remove,
        SaveTable,
        SaveTableAs,
        SnapshotAfter,
        SnapshotBefore,
        ToggleFreeze,
        UndoLast,
        UndoScan,
        Up,
    ]
);

pub fn bind(cx: &mut App) {
    // Text fields have bindings of their own; these win because they come later.
    const ANYWHERE: [Option<&str>; 2] = [Some("Stopar"), Some("Stopar > Input")];
    const LISTS: [Option<&str>; 2] = [Some("List"), Some("Search > Input")];
    macro_rules! bind {
        ($contexts:expr, $($keys:literal => $action:expr),+ $(,)?) => {
            for context in $contexts {
                cx.bind_keys([$(KeyBinding::new($keys, $action, context)),+]);
            }
        };
    }
    bind!(ANYWHERE,
        "ctrl-k" => Palette,
        "ctrl-p" => Processes,
        "ctrl-o" => OpenTable,
        "ctrl-s" => SaveTable,
        "ctrl-shift-s" => SaveTableAs,
        "ctrl-n" => NewScan,
        "ctrl-f" => Filter,
        "ctrl-1" => SnapshotBefore,
        "ctrl-2" => SnapshotAfter,
        "ctrl-shift-z" => UndoScan,
        "ctrl-t" => AddEntry,
        "ctrl-g" => AddGroup,
        "ctrl-q" => Quit,
        "alt-1" => FocusScan,
        "alt-2" => FocusResults,
        "alt-3" => FocusTable,
        "alt-4" => FocusPointers,
        "ctrl-b" => FindPaths,
        "tab" => Next,
        "shift-tab" => Previous,
        "escape" => Cancel,
    );
    // In a text field, undo belongs to the text.
    bind!([Some("Stopar")], "ctrl-z" => UndoLast);
    bind!(LISTS,
        "up" => Up,
        "down" => Down,
        "pageup" => PageUp,
        "pagedown" => PageDown,
        "enter" => Confirm,
    );
    bind!([Some("List")],
        "shift-up" => ExtendUp,
        "shift-down" => ExtendDown,
        "home" => First,
        "end" => Last,
        "left" => Collapse,
        "right" => Expand,
        "space" => ToggleFreeze,
        "f2" => EditValue,
        "shift-f2" => EditEntry,
        "delete" => Remove,
        "ctrl-c" => Copy,
    );
    bind!([Some("Form > Input")], "enter" => Confirm);
}
