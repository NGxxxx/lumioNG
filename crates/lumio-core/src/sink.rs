//! A callback that receives a stream of messages (progress, watch events, console output). Replaces
//! Tauri's `ipc::Channel`: the UI decides what to do with each message (usually hop to its event loop).
use std::sync::Arc;

pub struct Sink<T>(Arc<dyn Fn(T) + Send + Sync>);

impl<T> Clone for Sink<T> {
    fn clone(&self) -> Self {
        Sink(self.0.clone())
    }
}

impl<T> Sink<T> {
    pub fn new(f: impl Fn(T) + Send + Sync + 'static) -> Self {
        Sink(Arc::new(f))
    }

    /// A sink that drops everything.
    pub fn noop() -> Self {
        Sink(Arc::new(|_| {}))
    }

    /// Delivers `msg`. Never fails; returns `Result` so call sites written for `ipc::Channel::send` read unchanged.
    pub fn send(&self, msg: T) -> Result<(), std::convert::Infallible> {
        (self.0)(msg);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn delivers_in_order() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let sink = Sink::new(move |i: u32| g.lock().unwrap().push(i));
        for i in 0..1000 {
            sink.send(i).unwrap();
        }
        assert_eq!(*got.lock().unwrap(), (0..1000).collect::<Vec<_>>());
    }
}
