use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, RwLock};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::field::{Field, Visit};
use tracing::Subscriber;
use tracing_subscriber::layer::Context;
use tracing_subscriber::Layer;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerLogEntry {
    pub ts: i64,
    pub level: String,
    pub target: String,
    pub message: String,
}

/// Bounded in-memory ring buffer storing recent coordinator log lines for the Web Admin Dashboard.
#[derive(Clone)]
pub struct LogBuffer {
    inner: Arc<RwLock<VecDeque<ServerLogEntry>>>,
    capacity: usize,
}

impl LogBuffer {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(32);
        Self {
            inner: Arc::new(RwLock::new(VecDeque::with_capacity(cap))),
            capacity: cap,
        }
    }

    pub fn push(&self, level: &str, target: &str, message: impl Into<String>) {
        let entry = ServerLogEntry {
            ts: Utc::now().timestamp(),
            level: level.to_string(),
            target: target.to_string(),
            message: message.into(),
        };
        if let Ok(mut guard) = self.inner.write() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
    }

    /// Returns the newest `limit` entries ordered newest-first.
    pub fn recent(&self, limit: usize) -> Vec<ServerLogEntry> {
        let lim = limit.clamp(1, self.capacity);
        if let Ok(guard) = self.inner.read() {
            guard.iter().rev().take(lim).cloned().collect()
        } else {
            Vec::new()
        }
    }
}

/// `tracing_subscriber::Layer` that mirrors `coordinator` log events into [`LogBuffer`].
pub struct LogBufferLayer {
    buffer: LogBuffer,
}

impl LogBufferLayer {
    pub fn new(buffer: LogBuffer) -> Self {
        Self { buffer }
    }
}

struct MessageVisitor {
    message: String,
    extras: Vec<String>,
}

impl MessageVisitor {
    fn new() -> Self {
        Self {
            message: String::new(),
            extras: Vec::new(),
        }
    }

    fn into_string(self) -> String {
        if self.extras.is_empty() {
            self.message
        } else if self.message.is_empty() {
            self.extras.join(" ")
        } else {
            format!("{} ({})", self.message, self.extras.join(", "))
        }
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.extras.push(format!("{}={:?}", field.name(), value));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.extras.push(format!("{}={}", field.name(), value));
        }
    }
}

impl<S: Subscriber> Layer<S> for LogBufferLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let target = meta.target();
        if !target.starts_with("coordinator") {
            return;
        }
        let mut visitor = MessageVisitor::new();
        event.record(&mut visitor);
        let msg = visitor.into_string();
        if !msg.is_empty() {
            self.buffer.push(meta.level().as_str(), target, msg);
        }
    }
}
