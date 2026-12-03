//! In-process SSE invalidation bus with bounded subscriber count and lag detection.
use serde::{Deserialize, Serialize};
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};
use tokio::sync::broadcast;
use tokio_stream::{
    Stream,
    wrappers::{BroadcastStream, errors::BroadcastStreamRecvError},
};

pub const MAX_SSE_SUBSCRIBERS: usize = 32;
const EVENT_CHANNEL_CAPACITY: usize = 64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub boot_id: String,
    pub revision: u64,
    pub node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

pub struct EventBus {
    boot_id: String,
    revision: AtomicU64,
    tx: broadcast::Sender<SseEvent>,
    subscribers: AtomicUsize,
    closed: AtomicBool,
}

impl EventBus {
    /// Creates a new invalidation bus for the given daemon boot ID.
    pub fn new(boot_id: String) -> Arc<Self> {
        let (tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Arc::new(Self {
            boot_id,
            revision: AtomicU64::new(0),
            tx,
            subscribers: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        })
    }

    /// Ends existing SSE streams and refuses new subscriptions during shutdown.
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.publish("daemon_shutdown", "", None, None);
    }

    /// Returns the daemon's boot identifier.
    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    /// Returns the current monotonic event revision.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Returns the number of active SSE subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.subscribers.load(Ordering::Acquire)
    }

    /// Increments the monotonic revision and broadcasts an invalidation event.
    pub fn publish(
        &self,
        event: &str,
        node_id: &str,
        resource_id: Option<String>,
        operation_id: Option<String>,
    ) -> u64 {
        let revision = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        let payload = SseEvent {
            event: event.to_owned(),
            boot_id: self.boot_id.clone(),
            revision,
            node_id: node_id.to_owned(),
            resource_id,
            operation_id,
        };
        let _ = self.tx.send(payload);
        revision
    }

    /// Subscribes to invalidation events while enforcing `MAX_SSE_SUBSCRIBERS`.
    pub fn subscribe(self: &Arc<Self>) -> Result<EventSubscription, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("daemon shutting down".into());
        }
        let mut current = self.subscribers.load(Ordering::Acquire);
        loop {
            if current >= MAX_SSE_SUBSCRIBERS {
                return Err(format!(
                    "SSE subscriber limit ({MAX_SSE_SUBSCRIBERS}) reached"
                ));
            }
            match self.subscribers.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        Ok(EventSubscription {
            guard: SubscriberGuard(Arc::clone(self)),
            rx: self.tx.subscribe(),
            finished: false,
        })
    }

    fn resync_event(&self) -> SseEvent {
        SseEvent {
            event: "resync_required".into(),
            boot_id: self.boot_id.clone(),
            revision: self.revision(),
            node_id: String::new(),
            resource_id: None,
            operation_id: None,
        }
    }
}

struct SubscriberGuard(Arc<EventBus>);

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        self.0.subscribers.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct EventSubscription {
    guard: SubscriberGuard,
    rx: broadcast::Receiver<SseEvent>,
    finished: bool,
}

impl EventSubscription {
    /// Awaits the next event, emitting `resync_required` once before closing on lag.
    pub async fn next_event(&mut self) -> Option<SseEvent> {
        if self.finished || self.guard.0.closed.load(Ordering::Acquire) {
            return None;
        }
        match self.rx.recv().await {
            Ok(_) if self.guard.0.closed.load(Ordering::Acquire) => None,
            Ok(event) => Some(event),
            Err(broadcast::error::RecvError::Lagged(_)) => {
                self.finished = true;
                Some(self.guard.0.resync_event())
            }
            Err(broadcast::error::RecvError::Closed) => {
                self.finished = true;
                None
            }
        }
    }

    /// Converts this subscription into a `Stream` with identical lag-to-resync behavior.
    pub fn into_stream(self) -> impl Stream<Item = SseEvent> + Send + 'static {
        EventStream {
            guard: self.guard,
            stream: BroadcastStream::new(self.rx),
            finished: self.finished,
        }
    }
}

struct EventStream {
    guard: SubscriberGuard,
    stream: BroadcastStream<SseEvent>,
    finished: bool,
}

impl Stream for EventStream {
    type Item = SseEvent;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.finished || self.guard.0.closed.load(Ordering::Acquire) {
            return Poll::Ready(None);
        }
        match Pin::new(&mut self.stream).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(event))) => Poll::Ready(Some(event)),
            Poll::Ready(Some(Err(BroadcastStreamRecvError::Lagged(_)))) => {
                self.finished = true;
                Poll::Ready(Some(self.guard.0.resync_event()))
            }
            Poll::Ready(None) => {
                self.finished = true;
                Poll::Ready(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::StreamExt;

    #[tokio::test]
    async fn shutdown_wakes_idle_streams_and_refuses_new_subscribers() {
        let bus = EventBus::new("shutdown".into());
        let sub = bus.subscribe().unwrap();
        let mut stream = Box::pin(sub.into_stream());
        let close = bus.clone();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            close.close();
        });
        // A subscriber already polling must wake, not wait for the next metrics event.
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while stream.next().await.is_some() {}
        })
        .await
        .unwrap();
        assert!(bus.subscribe().is_err());
        drop(stream);
        assert_eq!(bus.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn monotonic_revisions_and_payload() {
        let bus = EventBus::new("boot-123".into());
        assert_eq!(bus.boot_id(), "boot-123");
        assert_eq!(bus.revision(), 0);

        let mut sub = bus.subscribe().unwrap();
        let r1 = bus.publish("snapshot_changed", "node-a", Some("env-1".into()), None);
        let r2 = bus.publish("operation_changed", "node-a", None, Some("op-9".into()));
        let r3 = bus.publish("peer_changed", "node-b", None, None);

        assert_eq!((r1, r2, r3), (1, 2, 3));
        assert_eq!(bus.revision(), 3);

        let e1 = sub.next_event().await.unwrap();
        assert_eq!(e1.event, "snapshot_changed");
        assert_eq!(e1.boot_id, "boot-123");
        assert_eq!(e1.revision, 1);
        assert_eq!(e1.node_id, "node-a");
        assert_eq!(e1.resource_id.as_deref(), Some("env-1"));
        assert_eq!(e1.operation_id, None);

        let e2 = sub.next_event().await.unwrap();
        assert_eq!(e2.revision, 2);
        assert_eq!(e2.operation_id.as_deref(), Some("op-9"));

        let e3 = sub.next_event().await.unwrap();
        assert_eq!(e3.revision, 3);
        assert_eq!(e3.event, "peer_changed");
    }

    #[tokio::test]
    async fn subscriber_cap_and_raii_drop_release() {
        let bus = EventBus::new("boot-cap".into());
        let mut subs = Vec::new();
        for _ in 0..MAX_SSE_SUBSCRIBERS {
            subs.push(bus.subscribe().unwrap());
        }
        assert_eq!(bus.subscriber_count(), MAX_SSE_SUBSCRIBERS);
        assert!(bus.subscribe().is_err());

        drop(subs.pop());
        assert_eq!(bus.subscriber_count(), MAX_SSE_SUBSCRIBERS - 1);

        let extra = bus.subscribe().unwrap();
        assert_eq!(bus.subscriber_count(), MAX_SSE_SUBSCRIBERS);
        drop(extra);
        drop(subs);
        assert_eq!(bus.subscriber_count(), 0);
    }

    #[tokio::test]
    async fn lagged_subscriber_receives_resync_required_and_closes() {
        let bus = EventBus::new("boot-lag".into());
        let mut sub = bus.subscribe().unwrap();

        for i in 0..(EVENT_CHANNEL_CAPACITY + 5) {
            bus.publish("snapshot_changed", "node-a", Some(format!("res-{i}")), None);
        }

        let resync = sub.next_event().await.unwrap();
        assert_eq!(resync.event, "resync_required");
        assert_eq!(resync.boot_id, "boot-lag");
        assert_eq!(resync.revision, (EVENT_CHANNEL_CAPACITY + 5) as u64);
        assert_eq!(resync.node_id, "");
        assert_eq!(resync.resource_id, None);
        assert_eq!(resync.operation_id, None);
        assert!(sub.next_event().await.is_none());

        // Also verify stream wrapper behavior and RAII drop release.
        let stream_sub = bus.subscribe().unwrap();
        for _ in 0..(EVENT_CHANNEL_CAPACITY + 1) {
            bus.publish("peer_changed", "node-b", None, None);
        }
        let mut stream = Box::pin(stream_sub.into_stream());
        let ev = stream.next().await.unwrap();
        assert_eq!(ev.event, "resync_required");
        assert!(stream.next().await.is_none());
        drop(stream);
        assert_eq!(bus.subscriber_count(), 1);
    }
}
