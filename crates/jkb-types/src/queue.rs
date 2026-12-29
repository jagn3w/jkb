//! Why a message-queue operation was refused: the data of `jkb_core::mq`'s refusals, kept here so
//! the kernel's error type can carry it without depending on the queue.

/// Why a queue operation was refused.
///
/// Deliberately NOT `#[non_exhaustive]`: `jkb-api` maps every variant to a stable wire code, and an
/// exhaustive match there is what makes a new refusal decide its code instead of arriving at clients
/// as `internal`.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum QueueError {
    /// The topic does not exist. Producers never create one implicitly: a topic's type and caps
    /// are decided once, by `mq::topic_create`.
    #[error("no such topic: {0}")]
    NoSuchTopic(String),
    /// `mq::topic_create` named an existing topic with a different spec.
    #[error("topic {0} already exists with a different spec")]
    TopicConflict(String),
    /// The group does not exist on this topic — never created, or removed by `mq::compact` after
    /// idling. The documented response is to recreate it from now and accept the gap.
    #[error("no such group {group} on topic {topic}")]
    NoSuchGroup {
        /// The topic.
        topic: String,
        /// The group.
        group: String,
    },
    /// The topic is at its cap and reaping everything every group has consumed would still not
    /// make room — the rest is unread by at least one group, or the topic has no groups at all.
    #[error(
        "topic {topic} is full ({messages} messages, {bytes} bytes held) and reaping what every \
         group has consumed would not make room"
    )]
    QueueFull {
        /// The topic.
        topic: String,
        /// Messages held when the send was refused (the refused send reaps nothing).
        messages: i64,
        /// Bytes held when the send was refused.
        bytes: i64,
    },
    /// A payload, key or name over its limit, or a message larger than its topic's whole cap.
    #[error("{what} is {bytes} bytes; the limit is {max}")]
    TooLarge {
        /// What was too large.
        what: &'static str,
        /// Its size.
        bytes: usize,
        /// The limit.
        max: usize,
    },
    /// A name, key or spec value that is not allowed.
    #[error("invalid {what}: {why}")]
    Invalid {
        /// What was invalid.
        what: &'static str,
        /// Why.
        why: String,
    },
    /// An ack beyond both the newest message the topic currently holds and the group's own position
    /// would pre-consume the future.
    #[error(
        "cannot ack seq {seq} on topic {topic}: the newest it can be acked through is {high} (the \
         newest message it holds, or the group's position)"
    )]
    AckBeyondEnd {
        /// The topic.
        topic: String,
        /// The seq acked.
        seq: i64,
        /// The highest seq that may be acked.
        high: i64,
    },
    /// A stored row that should be valid is not.
    #[error("corrupt queue row: {0}")]
    Corrupt(String),
    /// The first message a poll would hand over has a payload that does not parse. Named by `seq`
    /// so the consumer can ack past it; `send` refuses anything that would not parse back, so this
    /// needs a row written some other way.
    #[error("message {seq} on topic {topic} has an unreadable payload: {why}")]
    CorruptPayload {
        /// The topic.
        topic: String,
        /// The message.
        seq: i64,
        /// The parse error.
        why: String,
    },
}
