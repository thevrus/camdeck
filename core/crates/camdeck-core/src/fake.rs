//! In-memory camera for tests (Swift `FakeChannel`): answers GET_LEN/GET_CUR/GET_MIN/GET_MAX from tables
//! and records every call. Cloning shares the state, so a test keeps a handle after moving the backend
//! into a `Transport` or `Device`.

use crate::backend::{BackendError, ControlBackend, Permit, Query, Result};
use crate::control::StandardControl;
use crate::topology::ExtensionUnit;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

/// One call that reached the backend.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    StandardGet { id: &'static str, query: Query },
    StandardSet { id: &'static str, values: Vec<i64> },
    XuGet { unit: u8, selector: u8, query: Query, len: usize },
    XuSet { unit: u8, selector: u8, data: Vec<u8> },
}

/// A recorded SET_CUR on an extension unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XuWrite {
    pub unit: u8,
    pub selector: u8,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct FakeState {
    /// Extension-unit tables keyed by (unit id, selector). A SET_CUR overwrites `cur`.
    pub cur: HashMap<(u8, u8), Vec<u8>>,
    pub min: HashMap<(u8, u8), Vec<u8>>,
    pub max: HashMap<(u8, u8), Vec<u8>>,
    /// Standard-control tables keyed by control id; a standard SET overwrites `std_cur`.
    pub std_cur: HashMap<&'static str, Vec<i64>>,
    pub std_min: HashMap<&'static str, Vec<i64>>,
    pub std_max: HashMap<&'static str, Vec<i64>>,
    pub std_res: HashMap<&'static str, Vec<i64>>,
    pub std_def: HashMap<&'static str, Vec<i64>>,
    pub std_info: HashMap<&'static str, u8>,
    pub calls: Vec<Call>,
    pub xu_writes: Vec<XuWrite>,
}

#[derive(Clone, Default)]
pub struct FakeBackend {
    state: Arc<Mutex<FakeState>>,
}

fn io(context: &str) -> BackendError {
    BackendError::Io { code: -1, context: context.to_string() }
}

impl FakeBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Locked access to the tables and the call log.
    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Number of calls that reached the backend (failed ones included).
    pub fn requests(&self) -> usize {
        self.state().calls.len()
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state().calls.clone()
    }

    pub fn xu_writes(&self) -> Vec<XuWrite> {
        self.state().xu_writes.clone()
    }

    /// True when nothing was written (extension units or standard controls).
    pub fn no_writes(&self) -> bool {
        self.state().calls.iter().all(|c| !matches!(c, Call::XuSet { .. } | Call::StandardSet { .. }))
    }

    pub fn set_cur(&self, unit: u8, selector: u8, data: &[u8]) {
        self.state().cur.insert((unit, selector), data.to_vec());
    }
}

impl ControlBackend for FakeBackend {
    fn standard_get(&self, _permit: &Permit<'_>, control: &StandardControl, query: Query) -> Result<Vec<i64>> {
        let mut s = self.state();
        s.calls.push(Call::StandardGet { id: control.id, query });
        match query {
            Query::Info => s.std_info.get(control.id).map(|&b| vec![i64::from(b)]),
            Query::Min => s.std_min.get(control.id).cloned(),
            Query::Max => s.std_max.get(control.id).cloned(),
            Query::Res => s.std_res.get(control.id).cloned(),
            Query::Def => s.std_def.get(control.id).cloned(),
            Query::Cur => s.std_cur.get(control.id).cloned(),
            Query::Len => None,
        }
        .ok_or_else(|| io("fake standard_get"))
    }

    fn standard_set(&self, _permit: &Permit<'_>, control: &StandardControl, values: &[i64]) -> Result<()> {
        let mut s = self.state();
        s.calls.push(Call::StandardSet { id: control.id, values: values.to_vec() });
        s.std_cur.insert(control.id, values.to_vec());
        Ok(())
    }

    fn xu_get(&self, _permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, query: Query, len: usize) -> Result<Vec<u8>> {
        let mut s = self.state();
        s.calls.push(Call::XuGet { unit: unit.id, selector, query, len });
        let key = (unit.id, selector);
        if query == Query::Len {
            let c = s.cur.get(&key).ok_or_else(|| io("fake GET_LEN"))?;
            return Ok(vec![(c.len() & 0xFF) as u8, (c.len() >> 8) as u8]);
        }
        let table = match query {
            Query::Min => &s.min,
            Query::Max => &s.max,
            _ => &s.cur,
        };
        let b = table.get(&key).ok_or_else(|| io("fake xu_get"))?;
        Ok(b.iter().copied().take(len).collect())
    }

    fn xu_set(&self, _permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, data: &[u8]) -> Result<()> {
        let mut s = self.state();
        s.calls.push(Call::XuSet { unit: unit.id, selector, data: data.to_vec() });
        s.xu_writes.push(XuWrite { unit: unit.id, selector, data: data.to_vec() });
        s.cur.insert((unit.id, selector), data.to_vec());
        Ok(())
    }
}
