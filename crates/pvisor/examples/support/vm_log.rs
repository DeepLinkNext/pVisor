//! Inspect only the VM control diagnostics used by the dedicated probe process.
use serde_json::Value;
use std::sync::Mutex;

static ROWS: Mutex<Vec<Row>> = Mutex::new(Vec::new());

#[derive(Clone, serde::Serialize)]
pub struct Row {
    pub name: String,
    pub payload: Value,
}

pub fn rows() -> Vec<Row> {
    ROWS.lock().unwrap().clone()
}

pub fn install() {
    struct Probe;
    impl log::Log for Probe {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.target() == "pvisor::vm_control"
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                let text = record.args().to_string();
                let (name, payload) = text.split_once(' ').unwrap();
                ROWS.lock().unwrap().push(Row {
                    name: name.into(),
                    payload: serde_json::from_str(payload).unwrap(),
                });
            }
        }
        fn flush(&self) {}
    }
    log::set_logger(&Probe).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
}
