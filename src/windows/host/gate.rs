//! Navigations held until the user approves the site.
use super::*;

/// Unanswered navigations one view may hold; the oldest gives way.
pub(super) const MAX_HELD_GATES: usize = 16;

impl View {
    /// Remembers a cancelled navigation and asks main about it.
    pub(super) fn hold_for_gate(&self, url: &str) {
        thread_local! { static NEXT: Cell<u64> = const { Cell::new(0) }; }
        let id = NEXT.with(|next| {
            next.set(next.get() + 1);
            next.get()
        });
        let mut held = self.held_gates.borrow_mut();
        if held.len() == MAX_HELD_GATES {
            held.remove(0);
        }
        held.push((id, url.to_string()));
        protocol::emit(
            json!({ "event": "navigation-gate", "viewId": self.id, "url": url, "gateId": id }),
        );
    }

    /// Loads a held address the user approved. An unknown id was already superseded.
    pub(super) fn decide_gate(&self, id: u64, allow: bool) -> Result<()> {
        let url = {
            let mut held = self.held_gates.borrow_mut();
            let index = held.iter().position(|(held, _)| *held == id);
            index.map(|index| held.remove(index).1)
        };
        match url.filter(|_| allow) {
            Some(url) => self.load_approved(&url),
            None => Ok(()),
        }
    }

    /// The same origin is not asked about again until the gate is switched off.
    pub(super) fn load_approved(&self, url: &str) -> Result<()> {
        if self.navigation_gate.get() && self.gate_approvals.borrow_mut().allow(url).is_err() {
            return Err(windows::core::Error::from(E_INVALIDARG));
        }
        self.load(url)
    }
}
