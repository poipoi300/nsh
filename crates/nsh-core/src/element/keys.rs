//! Keyboard shortcuts of views ([`super::on_key`]; TS: `keymap.bind`).
//!
//! The platform matches keys against the surface's one table (the root's
//! `Prop::Keymap`) and reports a match with the root's `KeyCommand` event.
//! The core makes that table of JS's bindings and the views', and runs a
//! view's handler itself; the others go to JS. Views' binding ids start at
//! [`FIRST_ID`], above any JS gives, so the two never meet.

use std::rc::Rc;

use crate::{NodeId, ROOT_ID, keymap::KeyBinding};

/// A view's shortcut handler: it gets the keystroke as written and the physical code.
pub(crate) type KeyHandler = Rc<dyn Fn(&str, &str)>;

/// The first id of a view's binding.
pub(crate) const FIRST_ID: u32 = 1 << 31;

/// A view's binding: what the platform matches, the keystroke as written
/// (what the handler gets), the handler and the window it was bound in.
pub(crate) struct ViewKey {
    pub(crate) binding: KeyBinding,
    /// The dialog root of the window of the app's own whose tree bound
    /// it; `None` for the main window's.
    pub(crate) window: Option<super::ElementRef>,
    before_overlays: bool,
    pub(crate) text: Rc<str>,
    pub(crate) handler: KeyHandler,
}

impl ViewKey {
    fn window_id(&self) -> Option<NodeId> {
        self.window
            .as_ref()
            .map_or(Some(ROOT_ID), super::ElementRef::node)
    }
}

/// The views' bindings, oldest first (the newest that may fire wins).
#[derive(Default)]
pub(crate) struct ViewKeys {
    next: u32,
    pub(crate) list: Vec<ViewKey>,
    /// The list changed since the core last made the table.
    pub(crate) changed: bool,
    /// The last table left out a binding whose window was not mounted
    /// yet: the core makes it again once it is.
    pub(crate) unplaced: bool,
}

impl ViewKeys {
    /// Adds a binding; its id.
    pub(crate) fn add(
        &mut self,
        make: impl FnOnce(u32) -> KeyBinding,
        text: Rc<str>,
        handler: KeyHandler,
        window: Option<super::ElementRef>,
        before_overlays: bool,
    ) -> u32 {
        let id = FIRST_ID + self.next;
        self.next += 1;
        self.list.push(ViewKey {
            binding: make(id),
            text,
            handler,
            window,
            before_overlays,
        });
        self.changed = true;
        id
    }

    /// Removes binding `id`; returns it so it is dropped outside the borrow
    /// (its handler may own what removes others).
    pub(crate) fn remove(&mut self, id: u32) -> Option<ViewKey> {
        let i = self.list.iter().position(|k| k.binding.id == id)?;
        self.changed = true;
        Some(self.list.remove(i))
    }

    /// Bindings in dispatch order (last match wins). Leave out bindings
    /// whose window is not mounted yet.
    pub(crate) fn bindings(&mut self, overlay: Option<KeyBinding>) -> Vec<KeyBinding> {
        let mut ordinary = Vec::new();
        let mut priority = Vec::new();
        self.unplaced = false;
        for key in &self.list {
            let Some(window) = key.window_id() else {
                self.unplaced = true;
                continue;
            };
            if key.before_overlays {
                priority.push(key.binding.in_window(window));
            } else {
                ordinary.push(key.binding.in_window(window));
            }
        }
        ordinary.extend(overlay);
        ordinary.extend(priority);
        ordinary
    }

    /// A binding's keystroke, handler and the window where Escape continues
    /// to the overlay after an active interaction.
    pub(crate) fn handler(&self, id: u32) -> Option<(Rc<str>, KeyHandler, Option<NodeId>)> {
        self.list.iter().find(|k| k.binding.id == id).map(|k| {
            let overlay_window = if k.before_overlays {
                k.window_id()
            } else {
                None
            };
            (k.text.clone(), k.handler.clone(), overlay_window)
        })
    }
}
