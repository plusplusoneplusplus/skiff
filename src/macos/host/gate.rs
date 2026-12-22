//! Navigations held until the user approves the site.
use super::*;

pub(super) struct HeldGate {
    pub(super) id: u64,
    pub(super) url: String,
    pub(super) handler: RcBlock<dyn Fn(WKNavigationActionPolicy)>,
}

/// Held navigations per view; older ones are cancelled past this.
pub(super) const MAX_HELD_GATES: usize = 16;

impl View {
    /// Holds a gated main-frame load until main answers `navigation-decision`; true when held.
    pub(super) fn hold_for_gate(
        &self,
        url: &str,
        action: &WKNavigationAction,
        handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
    ) -> bool {
        if self.closed.get()
            || !self.navigation_gate.get()
            || self.gate_approvals.borrow().contains(url)
        {
            return false;
        }
        let kind = unsafe { action.navigationType() };
        let new_document = self.provisional.get()
            || !matches!(kind, WKNavigationType::BackForward | WKNavigationType::Reload);
        let current = if self.provisional.get() {
            self.policy_url.borrow().clone()
        } else {
            self.committed_url.borrow().clone()
        };
        if !protocol::gate_navigation(&current, url, new_document) {
            return false;
        }
        let id = NEXT_GATE.with(|next| {
            next.set(next.get() + 1);
            next.get()
        });
        let oldest = {
            let mut held = self.held_gates.borrow_mut();
            held.push(HeldGate { id, url: url.to_string(), handler: handler.copy() });
            (held.len() > MAX_HELD_GATES).then(|| held.remove(0))
        };
        if let Some(oldest) = oldest {
            oldest.handler.call((WKNavigationActionPolicy::Cancel,));
        }
        protocol::emit(
            json!({ "event": "navigation-gate", "viewId": self.id, "url": url, "gateId": id }),
        );
        true
    }

    /// Releases a held load. An unknown id was already superseded or cancelled.
    pub(super) fn decide_gate(&self, id: u64, allow: bool) {
        let gate = {
            let mut held = self.held_gates.borrow_mut();
            held.iter().position(|gate| gate.id == id).map(|index| held.remove(index))
        };
        let Some(gate) = gate else { return };
        if allow {
            // The same origin is not asked about again during this control turn.
            if let Err(error) = self.gate_approvals.borrow_mut().allow(&gate.url) {
                eprintln!("{error}");
            }
            *self.policy_url.borrow_mut() = gate.url.clone();
            // Main sees the approved load as loading before the reply, so control readiness
            // never settles in the gap before WebKit starts it. A redirect is already loading.
            if !self.provisional.get() {
                self.history.borrow_mut().requested();
                self.push();
            }
        }
        gate.handler.call((if allow {
            WKNavigationActionPolicy::Allow
        } else {
            WKNavigationActionPolicy::Cancel
        },));
    }

    pub(super) fn cancel_held_gates(&self) {
        let held: Vec<_> = self.held_gates.borrow_mut().drain(..).collect();
        for gate in held {
            gate.handler.call((WKNavigationActionPolicy::Cancel,));
        }
    }

    pub(super) fn set_navigation_gate(&self, enabled: bool) {
        self.navigation_gate.set(enabled);
        if !enabled {
            self.gate_approvals.borrow_mut().clear();
        }
    }
}
