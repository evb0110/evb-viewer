//! The document grant of each running assistant turn, after
//! `assistantMcpSessionScope.ts`. A provider process authenticates to the
//! embedded server with a token issued for its conversation; the token maps
//! to that conversation's binding. A binding names one window, one tab, the
//! shared document and what it said, and the turn generation. A request is
//! denied for a wrong session, a revoked token, another window or tab, or a
//! replaced document. The user may save and edit while a turn runs: only a
//! change planned before the user's edit is refused, once, so that the turn
//! reads again. Its own command's changes it follows silently.
use super::workspace::{Guard, TabView, WorkspaceView};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Binding {
    pub session: String,
    pub leave_unsaved: bool,
    pub turn: u64,
    pub window: u64,
    pub guard: Guard,
}

impl Binding {
    pub fn check_window(&self, window: Option<u64>) -> Result<(), String> {
        match window {
            Some(window) if window != self.window => Err(
                "Internal EVB MCP request targeted a different window than the bound assistant turn."
                    .into(),
            ),
            _ => Ok(()),
        }
    }

    pub fn check_tab_id(&self, tab: Option<&str>) -> Result<(), String> {
        match tab {
            Some(tab) if tab != self.guard.tab_id => Err(
                "Internal EVB MCP request targeted a different tab than the active assistant turn."
                    .into(),
            ),
            _ => Ok(()),
        }
    }

    pub fn check(&self, view: &WorkspaceView) -> Result<TabView, String> {
        let tab = view.tab(&self.guard.tab_id);
        self.guard.check_document(tab)?;
        Ok(tab.cloned().expect("checked"))
    }
}

/// The turn a request belongs to. An external request has none, and none ends for it.
#[derive(Clone, Default)]
pub struct Turn(Option<(Scopes, Binding)>);

impl Turn {
    pub fn of(scopes: &Scopes, binding: &Binding) -> Self {
        Self(Some((scopes.clone(), binding.clone())))
    }

    /// Follow the current revision, but only for the turn that admitted this request.
    pub fn binding(&self) -> Option<Binding> {
        let (scopes, binding) = self.0.as_ref()?;
        scopes
            .current(&binding.session)
            .filter(|live| live.turn == binding.turn)
    }

    pub fn over(&self) -> bool {
        self.scoped() && self.binding().is_none()
    }

    /// The turn's own command committed `successor`, or the turn was told of
    /// the change: follow it only while that turn still runs and the
    /// successor is the same tab and document.
    pub fn adopt(&self, binding: &Binding, successor: &Guard) -> bool {
        let Some((scopes, admitted)) = &self.0 else {
            return false;
        };
        let mut state = scopes.0.lock().unwrap();
        let Some(live) = state.bindings.get_mut(&admitted.session) else {
            return false;
        };
        if live.turn != admitted.turn
            || live != binding
            || live.guard.tab_id != successor.tab_id
            || live.guard.instance != successor.instance
        {
            return false;
        }
        live.guard = successor.clone();
        true
    }

    pub fn guard(&self) -> Option<&Guard> {
        self.0.as_ref().map(|(_, binding)| &binding.guard)
    }

    /// Only the receipt's private binding follows its own completed preparation.
    /// This is not an admission of new edits for the rest of the turn.
    pub(crate) fn prepared(&mut self, tab: &str, instance: Option<u64>, content: Option<String>) {
        if !self.over()
            && let Some((_, binding)) = &mut self.0
            && binding.guard.tab_id == tab
            && binding.guard.instance == instance
        {
            binding.guard.content = content;
        }
    }

    pub fn leave_unsaved(&self) -> bool {
        self.0.as_ref().is_some_and(|(_, b)| b.leave_unsaved)
    }

    /// An embedded turn's: it never brings its tab to the front.
    pub fn scoped(&self) -> bool {
        self.0.is_some()
    }
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

#[derive(Default)]
struct State {
    bindings: HashMap<String, Binding>,
    tokens: HashMap<[u8; 32], String>,
    next_turn: u64,
}

/// Shared by the embedded server's request threads and the UI thread.
#[derive(Clone, Default)]
pub struct Scopes(Arc<Mutex<State>>);

impl Scopes {
    pub fn next_turn(&self) -> u64 {
        let mut state = self.0.lock().unwrap();
        state.next_turn += 1;
        state.next_turn
    }

    /// Later turns get higher numbers than `last`, which a restored chat still shows.
    pub fn skip_turns(&self, last: u64) {
        let mut state = self.0.lock().unwrap();
        state.next_turn = state.next_turn.max(last);
    }

    /// A fresh token for one conversation's provider process.
    pub fn issue(&self, session: &str) -> std::io::Result<String> {
        let token = super::token::generate()?;
        self.0
            .lock()
            .unwrap()
            .tokens
            .insert(hash(&token), session.to_owned());
        Ok(token)
    }

    pub fn revoke_session(&self, session: &str) {
        let mut state = self.0.lock().unwrap();
        state.tokens.retain(|_, owner| owner != session);
        state.bindings.remove(session);
    }

    pub fn bind(&self, binding: Binding) {
        self.0
            .lock()
            .unwrap()
            .bindings
            .insert(binding.session.clone(), binding);
    }

    /// Ends a turn: later requests of its process find no binding.
    pub fn unbind(&self, session: &str, turn: u64) {
        let mut state = self.0.lock().unwrap();
        if state.bindings.get(session).is_some_and(|b| b.turn == turn) {
            state.bindings.remove(session);
        }
    }

    /// Authenticate and capture the request's turn under the same lock. An idle
    /// provider may still initialize and discover tools, but has no document grant.
    pub fn authenticate(&self, token: &str) -> Option<Turn> {
        let state = self.0.lock().unwrap();
        let session = state.tokens.get(&hash(token))?;
        Some(
            state
                .bindings
                .get(session)
                .map_or_else(Turn::default, |binding| Turn::of(self, binding)),
        )
    }

    pub fn current(&self, session: &str) -> Option<Binding> {
        self.0.lock().unwrap().bindings.get(session).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(content: &str) -> Guard {
        Guard {
            tab_id: "tab-a".into(),
            instance: Some(7),
            content: Some(content.into()),
        }
    }

    #[test]
    fn tokens_map_to_their_own_conversation_and_die_with_it() {
        let scopes = Scopes::default();
        let a = scopes.issue("a").unwrap();
        let b = scopes.issue("b").unwrap();
        assert_ne!(a, b);
        let idle = scopes.authenticate(&a).unwrap();
        assert!(idle.binding().is_none());
        let turn = scopes.next_turn();
        scopes.bind(Binding {
            leave_unsaved: false,
            session: "a".into(),
            turn,
            window: 1,
            guard: guard("r1"),
        });
        assert!(idle.binding().is_none());
        let admitted = scopes.authenticate(&a).unwrap();
        assert_eq!(admitted.binding().unwrap().turn, turn);
        assert!(scopes.authenticate(&b).unwrap().binding().is_none());
        assert!(scopes.authenticate(&"0".repeat(64)).is_none());
        scopes.revoke_session("a");
        assert!(scopes.authenticate(&a).is_none());
        assert!(admitted.over());
        assert!(scopes.authenticate(&b).unwrap().binding().is_none());
    }

    #[test]
    fn a_turn_follows_only_its_own_successor() {
        let scopes = Scopes::default();
        let turn = scopes.next_turn();
        let binding = Binding {
            leave_unsaved: false,
            session: "a".into(),
            turn,
            window: 1,
            guard: guard("r1"),
        };
        scopes.bind(binding.clone());
        let request = Turn::of(&scopes, &binding);
        // Another document is not a successor.
        let mut other = guard("r2");
        other.instance = Some(8);
        assert!(!request.adopt(&binding, &other));
        assert!(request.adopt(&binding, &guard("r2")));
        assert_eq!(scopes.current("a").unwrap().guard, guard("r2"));
        // A stale copy of the binding cannot move it again.
        assert!(!request.adopt(&binding, &guard("r3")));
        // A later turn's binding is not the old turn's to change.
        let next = Binding {
            turn: scopes.next_turn(),
            ..scopes.current("a").unwrap()
        };
        scopes.bind(next.clone());
        let old = Binding {
            turn,
            ..next.clone()
        };
        assert!(!request.adopt(&old, &guard("r4")));
        scopes.unbind("a", turn);
        assert!(scopes.current("a").is_some());
        scopes.unbind("a", next.turn);
        assert!(scopes.current("a").is_none());
    }
}
