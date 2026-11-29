#![allow(clippy::unwrap_used, reason = "tests fail loudly on a broken setup")]

use std::sync::{Arc, Mutex};

use saka_core::vocab::SpecDraftState;
use saka_testkit::{DraftTurn, Operator, Sim, SimConfig};
use serde_json::Value;

const STEPS: usize = 5_000;

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn architect_chat_logs_docs_map_and_commit_without_message_or_file_content() {
    let secret_msg = "SUPER_SECRET_OPERATOR_PROMPT_TOKEN_987";
    let secret_body = "SUPER_SECRET_FILE_BODY_TOKEN_654";
    let buffer = LogBuffer::default();
    let out = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || out.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let mut sim = Sim::new(SimConfig {
            operator: Operator::default(),
            ..SimConfig::default()
        });
        sim.world.script_draft(vec![DraftTurn::Write {
            path: "docs/notes/logcheck.md".into(),
            bytes: format!("# Note\n{secret_body}\n").into_bytes(),
        }]);
        let id = sim.create_chat(secret_msg, &[]).unwrap().draft.id;
        assert!(sim.run_until(STEPS, |s| {
            s.draft(id).draft.state == SpecDraftState::AwaitingOperator
        }));
        let engine = sim.engine();
        let cause = engine.cause("human:operator:local");
        sim.block_on(engine.commit_spec_draft(id, None, &cause, None))
            .unwrap();
        assert!(sim.run_until(STEPS, |s| {
            s.draft(id).draft.state == SpecDraftState::Succeeded
        }));
    });
    let raw = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<Value> = raw
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let docs_map_log = lines
        .iter()
        .find(|v| v["fields"]["message"] == "architect.docs_map")
        .unwrap_or_else(|| panic!("architect.docs_map log missing in:\n{raw}"));
    assert!(docs_map_log["fields"]["entries"].is_u64());
    assert!(docs_map_log["fields"]["bytes"].is_u64());
    let commit_log = lines
        .iter()
        .find(|v| v["fields"]["message"] == "architect.chat_commit")
        .unwrap_or_else(|| panic!("architect.chat_commit log missing in:\n{raw}"));
    assert_eq!(commit_log["fields"]["files"], 1);
    assert_eq!(commit_log["fields"]["specs"], 0);
    assert_eq!(commit_log["fields"]["problems"], 0);
    assert!(!raw.contains(secret_msg), "operator message leaked in logs");
    assert!(!raw.contains(secret_body), "file body leaked in logs");
}
