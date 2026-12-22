//! Navigation bookkeeping of one browser view.

use vstd::prelude::*;

verus! {

/// Independent of state snapshots and placement.
pub struct HistoryNavigation {
    pub pending: Option<u64>,
    pub document_ready: bool,
    pub loading: bool,
}

/// Everything that can happen to a view.
pub enum Event {
    Requested,
    Started(u64),
    Completed(u64, bool),
    SourceChanged(bool),
    Stop,
    Invalidate,
}

pub open spec fn initial() -> HistoryNavigation {
    HistoryNavigation { pending: None, document_ready: false, loading: false }
}

pub open spec fn next(s: HistoryNavigation, e: Event) -> HistoryNavigation {
    let gone = initial();
    match e {
        Event::Requested => HistoryNavigation { pending: None, loading: true, ..s },
        Event::Started(id) => HistoryNavigation {
            pending: Some(id),
            document_ready: false,
            loading: true,
        },
        Event::Completed(id, success) => if s.pending == Some(id) {
            HistoryNavigation { pending: None, document_ready: success, loading: false }
        } else {
            s
        },
        Event::SourceChanged(new_document) => if new_document {
            HistoryNavigation { document_ready: false, ..s }
        } else if s.document_ready && s.pending is None {
            HistoryNavigation { loading: false, ..s }
        } else {
            s
        },
        Event::Stop => if s.loading {
            gone
        } else {
            s
        },
        Event::Invalidate => gone,
    }
}

/// The state after `events`.
pub open spec fn after(events: Seq<Event>) -> HistoryNavigation
    decreases events.len(),
{
    if events.len() == 0 {
        initial()
    } else {
        next(after(events.drop_last()), events.last())
    }
}

impl HistoryNavigation {
    pub fn new() -> (r: Self)
        ensures
            r == initial(),
    {
        HistoryNavigation { pending: None, document_ready: false, loading: false }
    }

    /// Reserve readiness before the engine asynchronously reports navigation start.
    pub fn requested(&mut self)
        ensures
            *final(self) == next(*old(self), Event::Requested),
    {
        self.pending = None;
        self.loading = true;
    }

    pub fn loading(&self) -> (r: bool)
        ensures
            r == self.loading,
    {
        self.loading
    }

    pub fn started(&mut self, id: u64)
        ensures
            *final(self) == next(*old(self), Event::Started(id)),
    {
        self.loading = true;
        self.pending = Some(id);
        self.document_ready = false;
    }

    /// None means a superseded, stopped or already-consumed navigation.
    pub fn completed(&mut self, id: u64, success: bool) -> (r: Option<bool>)
        ensures
            *final(self) == next(*old(self), Event::Completed(id, success)),
            r == if old(self).pending == Some(id) { Some(success) } else { None },
    {
        match self.pending {
            Some(pending) if pending == id => {
                self.pending = None;
                self.loading = false;
                self.document_ready = success;
                Some(success)
            },
            _ => None,
        }
    }

    pub fn source_changed(&mut self, new_document: bool) -> (r: bool)
        ensures
            *final(self) == next(*old(self), Event::SourceChanged(new_document)),
            r == final(self).document_ready,
    {
        if new_document {
            self.document_ready = false;
            return false;
        }
        // Fragment and same-document history navigation have no NavigationStarting.
        if self.document_ready && self.pending.is_none() {
            self.loading = false;
        }
        self.document_ready
    }

    pub fn title_changed(&self) -> (r: bool)
        ensures
            r == (self.document_ready && !self.loading),
    {
        self.document_ready && !self.loading
    }

    pub fn stop(&mut self)
        ensures
            *final(self) == next(*old(self), Event::Stop),
    {
        if self.loading {
            self.invalidate();
        }
    }

    pub fn invalidate(&mut self)
        ensures
            *final(self) == next(*old(self), Event::Invalidate),
    {
        self.loading = false;
        self.pending = None;
        self.document_ready = false;
    }
}

/// What takes the current navigation away: a newer one, a stop, a crash, or its completion.
pub open spec fn supersedes(e: Event, id: u64) -> bool {
    match e {
        Event::Requested | Event::Started(_) | Event::Stop | Event::Invalidate => true,
        Event::Completed(done, _) => done == id,
        Event::SourceChanged(_) => false,
    }
}

/// Navigation `id` started at `at` and nothing since took it away.
pub open spec fn current(events: Seq<Event>, id: u64, at: int) -> bool {
    &&& 0 <= at < events.len()
    &&& events[at] == Event::Started(id)
    &&& forall|k: int| at < k < events.len() ==> !supersedes(#[trigger] events[k], id)
}

/// What makes the loaded document stop being the page on screen.
pub open spec fn replaces_document(e: Event) -> bool {
    match e {
        Event::Started(_) | Event::SourceChanged(true) | Event::Invalidate => true,
        _ => false,
    }
}

/// The page on screen loaded successfully at `at` and nothing since replaced it.
pub open spec fn loaded(events: Seq<Event>, id: u64, at: int) -> bool {
    &&& 0 <= at < events.len()
    &&& events[at] == Event::Completed(id, true)
    &&& exists|start: int| current(events.take(at), id, start)
    &&& forall|k: int| at < k < events.len() ==> !replaces_document(#[trigger] events[k])
}

/// Whatever the order of events, a completion counts only for the latest navigation, and
/// only once.
pub proof fn lemma_only_the_current_navigation_completes(events: Seq<Event>, id: u64)
    ensures
        after(events).pending is Some ==> after(events).loading,
        after(events).pending == Some(id) ==> exists|at: int| current(events, id, at),
    decreases events.len(),
{
    if events.len() > 0 {
        let before = events.drop_last();
        lemma_only_the_current_navigation_completes(before, id);
        if after(events).pending == Some(id) {
            let last = events.len() - 1;
            if events[last] == Event::Started(id) {
                assert(current(events, id, last));
            } else {
                let at = choose|at: int| current(before, id, at);
                assert forall|k: int| at < k < events.len() implies !supersedes(
                    #[trigger] events[k],
                    id,
                ) by {
                    if k < last {
                        assert(before[k] == events[k]);
                    }
                }
                assert(current(events, id, at));
            }
        }
    }
}

/// A visit or title is reported only for a page that loaded successfully as the latest
/// navigation and is still the one shown.
pub proof fn lemma_ready_means_loaded(events: Seq<Event>)
    ensures
        after(events).document_ready ==> exists|id: u64, at: int| loaded(events, id, at),
    decreases events.len(),
{
    if events.len() > 0 && after(events).document_ready {
        let before = events.drop_last();
        let last = events.len() - 1;
        lemma_ready_means_loaded(before);
        let completes = match events[last] {
            Event::Completed(id, _) => after(before).pending == Some(id),
            _ => false,
        };
        if completes {
            let id = events[last]->Completed_0;
            lemma_only_the_current_navigation_completes(before, id);
            assert(events.take(last) =~= before);
            assert(loaded(events, id, last));
        } else {
            let (id, at) = choose|id: u64, at: int| loaded(before, id, at);
            assert(before.take(at) =~= events.take(at));
            assert forall|k: int| at < k < events.len() implies !replaces_document(
                #[trigger] events[k],
            ) by {
                if k < last {
                    assert(before[k] == events[k]);
                }
            }
            assert(before[at] == events[at]);
            assert(loaded(events, id, at));
        }
    }
}

} // verus!

impl Default for HistoryNavigation {
    fn default() -> Self {
        Self::new()
    }
}
