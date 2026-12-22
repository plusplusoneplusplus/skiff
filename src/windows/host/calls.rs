//! Runs `async` work on the UI thread, where WebView2 completes its calls. A page command
//! takes several DevTools calls, one after another; this keeps such a chain readable.
use super::*;
use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
};

struct Task {
    /// Empty while it runs and once it is done.
    future: RefCell<Option<Pin<Box<dyn Future<Output = ()>>>>>,
    /// An answer came while it was running.
    woken: Cell<bool>,
}

thread_local! { static RUNNING: RefCell<Option<Rc<Task>>> = const { RefCell::new(None) }; }

pub fn spawn(future: impl Future<Output = ()> + 'static) {
    Task::run(&Rc::new(Task {
        future: RefCell::new(Some(Box::pin(future))),
        woken: Cell::new(false),
    }));
}

impl Task {
    fn run(self: &Rc<Self>) {
        self.woken.set(true);
        let Some(mut future) = self.future.borrow_mut().take() else { return };
        while self.woken.replace(false) {
            let previous = RUNNING.replace(Some(self.clone()));
            let poll = future.as_mut().poll(&mut Context::from_waker(Waker::noop()));
            RUNNING.set(previous);
            if poll.is_ready() {
                return;
            }
        }
        *self.future.borrow_mut() = Some(future);
    }
}

struct Slot<T> {
    value: Option<T>,
    waiting: Option<Rc<Task>>,
}

/// The promise of one value: `Sender` fills it, awaiting `Answer` takes it. A sender
/// dropped without a value leaves `None`, so a call WebView2 forgets still ends.
pub struct Sender<T>(Rc<RefCell<Slot<Option<T>>>>);
pub struct Answer<T>(Rc<RefCell<Slot<Option<T>>>>);

pub fn answer<T>() -> (Sender<T>, Answer<T>) {
    let slot = Rc::new(RefCell::new(Slot { value: None, waiting: None }));
    (Sender(slot.clone()), Answer(slot))
}

impl<T> Sender<T> {
    pub fn send(self, value: T) {
        self.0.borrow_mut().value = Some(Some(value));
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let waiting = {
            let mut slot = self.0.borrow_mut();
            slot.value.get_or_insert(None);
            slot.waiting.take()
        };
        if let Some(task) = waiting {
            task.run();
        }
    }
}

impl<T> Future for Answer<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.borrow_mut();
        match slot.value.take() {
            Some(value) => Poll::Ready(value),
            None => {
                slot.waiting = RUNNING.with_borrow(Clone::clone);
                Poll::Pending
            }
        }
    }
}

impl View {
    /// One DevTools call, in a frame's session or the page's own. The call goes out now;
    /// awaiting the result only waits for it.
    pub fn devtools(
        &self,
        session: Option<&str>,
        (method, params): devtools::Call,
    ) -> impl Future<Output = std::result::Result<serde_json::Value, String>> + 'static {
        let (sender, answer) = answer();
        let sender = Cell::new(Some(sender));
        let handler =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
                let value = match result {
                    Ok(()) => serde_json::from_str(&json).map_err(|error| error.to_string()),
                    // DevTools explains itself; the HRESULT says little.
                    Err(error) => Err(serde_json::from_str::<serde_json::Value>(&json)
                        .ok()
                        .and_then(|reply| reply["message"].as_str().map(str::to_string))
                        .unwrap_or_else(|| error.to_string())),
                };
                if let Some(sender) = sender.take() {
                    sender.send(value);
                }
                Ok(())
            }));
        let (method, params) = (HSTRING::from(method), HSTRING::from(params.to_string()));
        let sent = unsafe {
            match session {
                None => self.webview.CallDevToolsProtocolMethod(&method, &params, &handler),
                Some(session) => self.webview.cast::<ICoreWebView2_11>().and_then(|webview| {
                    webview.CallDevToolsProtocolMethodForSession(
                        &HSTRING::from(session),
                        &method,
                        &params,
                        &handler,
                    )
                }),
            }
        };
        drop(handler);
        async move {
            sent.map_err(|error| error.to_string())?;
            answer.await.unwrap_or_else(|| Err("The browser view closed.".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_resume_with_each_answer_in_turn() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (first, one) = answer();
        let (second, two) = answer::<i32>();
        let (ready, three) = answer();
        ready.send(3);
        let log = seen.clone();
        spawn(async move {
            let value = three.await;
            log.borrow_mut().push(value);
            let value = one.await;
            log.borrow_mut().push(value);
            let value = two.await;
            log.borrow_mut().push(value);
        });
        assert_eq!(*seen.borrow(), [Some(3)]);
        first.send(1);
        assert_eq!(*seen.borrow(), [Some(3), Some(1)]);
        drop(second);
        assert_eq!(*seen.borrow(), [Some(3), Some(1), None]);
    }
}
