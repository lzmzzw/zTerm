// Author: Liz
use std::{
    collections::HashMap,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose, Engine as _};
use tauri::{AppHandle, Emitter};

use crate::{
    models::terminal::TerminalDataEvent,
    services::terminal_output_flow::{
        TerminalOutputFlow, TerminalOutputFlowLease, TerminalOutputReservation,
    },
};

const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
const FLUSH_DATA_THRESHOLD_BYTES: usize = 64 * 1024;
const OUTPUT_QUEUE_CAPACITY: usize = 256;
const RAW_BINARY_LATCH_DURATION: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct TerminalOutputDispatcher {
    sender: Option<mpsc::SyncSender<TerminalOutputMessage>>,
    flow: std::sync::Arc<TerminalOutputFlow>,
}

impl TerminalOutputDispatcher {
    pub fn new(app: Option<AppHandle>) -> Self {
        let flow = std::sync::Arc::new(TerminalOutputFlow::default());
        let Some(app) = app else {
            return Self { sender: None, flow };
        };
        let (sender, receiver) = mpsc::sync_channel(OUTPUT_QUEUE_CAPACITY);
        thread::spawn(move || run_dispatcher(app, receiver));
        Self {
            sender: Some(sender),
            flow,
        }
    }

    pub fn push(&self, runtime_session_id: &str, data: String, raw_bytes: Vec<u8>) -> bool {
        if data.is_empty() && raw_bytes.is_empty() {
            return true;
        }
        // Headless services and unit tests do not have an event consumer. They
        // deliberately keep the existing direct reader behavior.
        let Some(sender) = &self.sender else {
            return true;
        };
        let byte_len = if raw_bytes.is_empty() {
            data.len()
        } else {
            raw_bytes.len()
        };
        let Some(flow) = self.flow.reserve(runtime_session_id, byte_len) else {
            return false;
        };
        sender
            .send(TerminalOutputMessage::Output {
                runtime_session_id: runtime_session_id.to_string(),
                data,
                raw_bytes,
                flow,
            })
            .is_ok()
    }

    pub fn open_runtime(&self, runtime_session_id: &str) -> TerminalOutputFlowLease {
        self.flow.open(runtime_session_id)
    }

    pub fn acknowledge_runtime(
        &self,
        runtime_session_id: &str,
        generation: u64,
        sequence: u64,
    ) -> bool {
        self.flow
            .acknowledge(runtime_session_id, generation, sequence)
    }

    pub fn close_runtime(&self, runtime_session_id: &str, generation: Option<u64>) {
        self.flow.close(runtime_session_id, generation);
    }

    pub fn remove_runtime(&self, runtime_session_id: &str) {
        self.flow.remove(runtime_session_id);
        if let Some(sender) = &self.sender {
            let _ = sender.send(TerminalOutputMessage::RemoveRuntime {
                runtime_session_id: runtime_session_id.to_string(),
            });
        }
    }

    pub fn stop_reason(&self, runtime_session_id: &str) -> Option<String> {
        self.flow.stop_reason(runtime_session_id)
    }

    pub fn flush_runtime(&self, runtime_session_id: &str) {
        let Some(sender) = &self.sender else {
            return;
        };
        let (ack_sender, ack_receiver) = mpsc::channel();
        let _ = sender.send(TerminalOutputMessage::FlushRuntime {
            runtime_session_id: runtime_session_id.to_string(),
            ack: ack_sender,
        });
        let _ = ack_receiver.recv_timeout(Duration::from_millis(500));
    }
}

enum TerminalOutputMessage {
    Output {
        runtime_session_id: String,
        data: String,
        raw_bytes: Vec<u8>,
        flow: TerminalOutputReservation,
    },
    FlushRuntime {
        runtime_session_id: String,
        ack: mpsc::Sender<()>,
    },
    RemoveRuntime {
        runtime_session_id: String,
    },
}

fn run_dispatcher(app: AppHandle, receiver: mpsc::Receiver<TerminalOutputMessage>) {
    run_dispatcher_events(receiver, |event| {
        let _ = app.emit("terminal:data", event);
    });
}

fn run_dispatcher_events(
    receiver: mpsc::Receiver<TerminalOutputMessage>,
    mut emit: impl FnMut(TerminalDataEvent),
) {
    let mut batcher = TerminalOutputBatcher::default();
    let mut flush_at = Instant::now() + FLUSH_INTERVAL;
    loop {
        let now = Instant::now();
        if now >= flush_at {
            for event in batcher.flush_all() {
                emit(event);
            }
            flush_at = now + FLUSH_INTERVAL;
        }
        match receiver.recv_timeout(flush_at.saturating_duration_since(Instant::now())) {
            Ok(TerminalOutputMessage::Output {
                runtime_session_id,
                data,
                raw_bytes,
                flow,
            }) => {
                for event in batcher.push(runtime_session_id, data, raw_bytes, flow) {
                    emit(event);
                }
            }
            Ok(TerminalOutputMessage::FlushRuntime {
                runtime_session_id,
                ack,
            }) => {
                if let Some(event) = batcher.flush_runtime(&runtime_session_id) {
                    emit(event);
                }
                let _ = ack.send(());
            }
            Ok(TerminalOutputMessage::RemoveRuntime { runtime_session_id }) => {
                batcher.remove_runtime(&runtime_session_id);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                for event in batcher.flush_all() {
                    emit(event);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                for event in batcher.flush_all() {
                    emit(event);
                }
                return;
            }
        }
    }
}

#[derive(Default)]
struct TerminalOutputBatcher {
    pending: HashMap<String, PendingTerminalOutput>,
    raw_binary_until: HashMap<String, Instant>,
}

#[derive(Default)]
struct PendingTerminalOutput {
    data: String,
    raw_bytes: Vec<u8>,
    generation: u64,
    sequence: u64,
}

impl TerminalOutputBatcher {
    fn push(
        &mut self,
        runtime_session_id: String,
        data: String,
        raw_bytes: Vec<u8>,
        flow: TerminalOutputReservation,
    ) -> Vec<TerminalDataEvent> {
        let mut flushed = Vec::new();
        if self
            .pending
            .get(&runtime_session_id)
            .is_some_and(|existing| {
                existing.generation != 0 && existing.generation != flow.generation
            })
        {
            if let Some(event) = self.flush_runtime(&runtime_session_id) {
                flushed.push(event);
            }
        }
        let pending = self.pending.entry(runtime_session_id.clone()).or_default();
        pending.data.push_str(&data);
        pending.raw_bytes.extend(raw_bytes);
        pending.generation = flow.generation;
        pending.sequence = flow.sequence;
        if pending.raw_bytes.len() >= FLUSH_DATA_THRESHOLD_BYTES
            || pending.data.len() >= FLUSH_DATA_THRESHOLD_BYTES
        {
            if let Some(event) = self.flush_runtime(&runtime_session_id) {
                flushed.push(event);
            }
        }
        flushed
    }

    fn remove_runtime(&mut self, runtime_session_id: &str) {
        self.pending.remove(runtime_session_id);
        self.raw_binary_until.remove(runtime_session_id);
    }

    fn flush_runtime(&mut self, runtime_session_id: &str) -> Option<TerminalDataEvent> {
        let pending = self.pending.remove(runtime_session_id)?;
        if pending.data.is_empty() && pending.raw_bytes.is_empty() {
            return None;
        }
        let (data, data_base64) = if pending.raw_bytes.is_empty() {
            (pending.data, String::new())
        } else {
            let now = Instant::now();
            let has_zdle = pending.raw_bytes.contains(&0x18);
            if has_zdle {
                self.raw_binary_until.insert(
                    runtime_session_id.to_string(),
                    now + RAW_BINARY_LATCH_DURATION,
                );
            }
            let latched = match self.raw_binary_until.get(runtime_session_id) {
                Some(&until) if now < until => true,
                Some(_) => {
                    self.raw_binary_until.remove(runtime_session_id);
                    false
                }
                None => false,
            };
            let needs_raw = latched || has_zdle || pending.raw_bytes.last() == Some(&0x2a);
            if needs_raw {
                (
                    String::new(),
                    general_purpose::STANDARD.encode(pending.raw_bytes),
                )
            } else {
                match String::from_utf8(pending.raw_bytes) {
                    Ok(utf8) => (utf8, String::new()),
                    Err(error) => (
                        String::new(),
                        general_purpose::STANDARD.encode(error.into_bytes()),
                    ),
                }
            }
        };
        Some(TerminalDataEvent {
            runtime_session_id: runtime_session_id.to_string(),
            generation: pending.generation,
            sequence: pending.sequence,
            data,
            data_base64,
        })
    }

    fn flush_all(&mut self) -> Vec<TerminalDataEvent> {
        let runtime_ids = self.pending.keys().cloned().collect::<Vec<_>>();
        runtime_ids
            .into_iter()
            .filter_map(|runtime_id| self.flush_runtime(&runtime_id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::TerminalOutputBatcher;
    use crate::services::terminal_output_flow::TerminalOutputReservation;

    fn flow(sequence: u64) -> TerminalOutputReservation {
        TerminalOutputReservation {
            generation: 1,
            sequence,
        }
    }

    #[test]
    fn terminal_output_dispatcher_delivers_raw_only_chunks_with_ack_metadata() {
        use std::{
            sync::{mpsc, Arc},
            time::Duration,
        };
        let (sender, receiver) = mpsc::sync_channel(4);
        let dispatcher = super::TerminalOutputDispatcher {
            sender: Some(sender),
            flow: Arc::new(crate::services::terminal_output_flow::TerminalOutputFlow::default()),
        };
        let _lease = dispatcher.open_runtime("raw");
        assert!(dispatcher.push("raw", String::new(), vec![0xe4]));
        let message = receiver
            .recv_timeout(Duration::from_millis(100))
            .expect("raw-only chunk must not be dropped");
        let super::TerminalOutputMessage::Output {
            runtime_session_id,
            data,
            raw_bytes,
            flow,
        } = message
        else {
            panic!("expected output message");
        };
        let mut batcher = TerminalOutputBatcher::default();
        batcher.push(runtime_session_id, data, raw_bytes, flow);
        let event = batcher
            .flush_runtime("raw")
            .expect("raw-only batch must flush");
        assert_eq!(event.data, "");
        assert_eq!(event.data_base64, "5A==");
        assert_eq!(event.sequence, 1);
        assert!(dispatcher.acknowledge_runtime("raw", event.generation, event.sequence));
    }

    #[test]
    fn continuous_other_runtime_does_not_delay_small_output() {
        use std::{sync::mpsc, thread, time::Duration};
        let (sender, receiver) = mpsc::channel();
        let (emitted, events) = mpsc::channel();
        let worker = thread::spawn(move || {
            super::run_dispatcher_events(receiver, |event| {
                emitted.send(event).unwrap();
            })
        });
        sender
            .send(super::TerminalOutputMessage::Output {
                runtime_session_id: "quiet".into(),
                data: "prompt".into(),
                raw_bytes: b"prompt".to_vec(),
                flow: flow(1),
            })
            .unwrap();
        let producer = thread::spawn(move || {
            for _ in 0..100 {
                sender
                    .send(super::TerminalOutputMessage::Output {
                        runtime_session_id: "busy".into(),
                        data: "x".into(),
                        raw_bytes: vec![b'x'],
                        flow: flow(1),
                    })
                    .unwrap();
                thread::sleep(Duration::from_millis(2));
            }
        });
        let event = events.recv_timeout(Duration::from_millis(100));
        let mut saw_quiet = event
            .as_ref()
            .is_ok_and(|event| event.runtime_session_id == "quiet");
        if !saw_quiet {
            saw_quiet = events
                .recv_timeout(Duration::from_millis(30))
                .is_ok_and(|event| event.runtime_session_id == "quiet");
        }
        producer.join().unwrap();
        worker.join().unwrap();
        assert!(
            saw_quiet,
            "quiet runtime must flush on a deadline under continuous traffic"
        );
    }

    #[test]
    fn terminal_output_batcher_combines_chunks_with_raw_base64_continuity() {
        let mut batcher = TerminalOutputBatcher::default();

        assert!(batcher
            .push(
                "runtime-1".to_string(),
                "a".to_string(),
                vec![0x61],
                flow(1)
            )
            .is_empty());
        assert!(batcher
            .push(
                "runtime-1".to_string(),
                "b".to_string(),
                vec![0x62, 0xff],
                flow(2)
            )
            .is_empty());

        let event = batcher
            .flush_runtime("runtime-1")
            .expect("runtime output should flush");
        assert_eq!(event.runtime_session_id, "runtime-1");
        assert_eq!((event.generation, event.sequence), (1, 2));
        assert_eq!(event.data, "");
        assert_eq!(event.data_base64, "YWL/");
    }

    #[test]
    fn pure_utf8_chunks_without_zmodem_markers_emit_only_text_payload() {
        let mut batcher = TerminalOutputBatcher::default();
        assert!(batcher
            .push(
                "utf8".to_string(),
                String::new(),
                "hello 中文🚀\r\n".as_bytes().to_vec(),
                flow(1),
            )
            .is_empty());

        let event = batcher
            .flush_runtime("utf8")
            .expect("UTF-8 batch should flush");
        assert_eq!(event.data, "hello 中文🚀\r\n");
        assert!(event.data_base64.is_empty());
        let json = serde_json::to_string(&event).expect("event should serialize");
        assert!(
            !json.contains("data_base64"),
            "empty data_base64 must be omitted from IPC JSON"
        );
    }

    #[test]
    fn zmodem_trailing_star_and_invalid_utf8_emit_base64_only_and_latch_raw_mode() {
        use base64::{engine::general_purpose, Engine as _};

        let mut batcher = TerminalOutputBatcher::default();

        // Trailing '*' (0x2a) could be the start of a ZMODEM header split across reads.
        batcher.push("star".to_string(), String::new(), b"prompt*".to_vec(), flow(1));
        let star_event = batcher
            .flush_runtime("star")
            .expect("trailing star should flush");
        assert_eq!(star_event.data, "");
        assert_eq!(
            star_event.data_base64,
            general_purpose::STANDARD.encode(b"prompt*")
        );

        // Split/invalid UTF-8 falls back cleanly to base64-only without corrupting bytes.
        batcher.push(
            "split".to_string(),
            String::new(),
            vec![0xe4, 0xb8],
            flow(1),
        );
        let split_event = batcher
            .flush_runtime("split")
            .expect("split UTF-8 should flush");
        assert_eq!(split_event.data, "");
        assert_eq!(
            split_event.data_base64,
            general_purpose::STANDARD.encode([0xe4, 0xb8])
        );

        // 0x18 (ZDLE / ZMODEM) emits base64-only and latches raw mode for follow-up packets.
        batcher.push(
            "zmodem".to_string(),
            String::new(),
            b"rz\r**\x18B00000000000000\r\n".to_vec(),
            flow(1),
        );
        let first = batcher
            .flush_runtime("zmodem")
            .expect("ZMODEM header should flush");
        assert_eq!(first.data, "");
        assert_eq!(
            first.data_base64,
            general_purpose::STANDARD.encode(b"rz\r**\x18B00000000000000\r\n")
        );

        // Follow-up pure-ASCII ZMODEM packet must still stay base64-only while latched.
        batcher.push(
            "zmodem".to_string(),
            String::new(),
            b"follow-up-packet".to_vec(),
            flow(2),
        );
        let followup = batcher
            .flush_runtime("zmodem")
            .expect("follow-up packet should flush");
        assert_eq!(followup.data, "");
        assert_eq!(
            followup.data_base64,
            general_purpose::STANDARD.encode(b"follow-up-packet")
        );

        // Removing the runtime clears the raw-binary latch.
        batcher.remove_runtime("zmodem");
        batcher.push(
            "zmodem".to_string(),
            String::new(),
            b"normal-text".to_vec(),
            flow(3),
        );
        let after_remove = batcher
            .flush_runtime("zmodem")
            .expect("text after remove should flush");
        assert_eq!(after_remove.data, "normal-text");
        assert!(after_remove.data_base64.is_empty());
    }

    #[test]
    fn terminal_output_batcher_flushes_only_requested_runtime_before_exit() {
        let mut batcher = TerminalOutputBatcher::default();
        batcher.push(
            "runtime-1".to_string(),
            "one".to_string(),
            b"one".to_vec(),
            flow(1),
        );
        batcher.push(
            "runtime-2".to_string(),
            "two".to_string(),
            b"two".to_vec(),
            flow(1),
        );

        let event = batcher
            .flush_runtime("runtime-1")
            .expect("first runtime should flush");
        assert_eq!(event.data, "one");

        let remaining = batcher.flush_all();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].runtime_session_id, "runtime-2");
        assert_eq!(remaining[0].data, "two");
    }

    #[test]
    fn terminal_output_batcher_flushes_previous_generation_before_merging_new_generation() {
        let mut batcher = TerminalOutputBatcher::default();
        assert!(batcher
            .push(
                "runtime-1".to_string(),
                "old".to_string(),
                b"old".to_vec(),
                TerminalOutputReservation {
                    generation: 1,
                    sequence: 1,
                },
            )
            .is_empty());

        let flushed = batcher.push(
            "runtime-1".to_string(),
            "new".to_string(),
            b"new".to_vec(),
            TerminalOutputReservation {
                generation: 2,
                sequence: 1,
            },
        );
        assert_eq!(flushed.len(), 1);
        assert_eq!((flushed[0].generation, flushed[0].sequence), (1, 1));
        assert_eq!(flushed[0].data, "old");

        let next = batcher
            .flush_runtime("runtime-1")
            .expect("new generation should flush separately");
        assert_eq!((next.generation, next.sequence), (2, 1));
        assert_eq!(next.data, "new");
    }
}
