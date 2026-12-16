//! [`ControlBackend`] over any [`KsDevice`]: every decision about which KS request to send and how to
//! read the answer lives here, with no OS calls, so it runs against a fake camera in the host tests.

use super::convert::{self, AutoStyle, Kind, Mapping, PropSet, Scale};
use super::ks::{self, BasicSupport, ControlValue, Guid};
use camdeck_core::backend::{BackendError, ControlBackend, Permit, Query, Result};
use camdeck_core::control::StandardControl;
use camdeck_core::topology::{ExtensionUnit, Topology};
use camdeck_core::transport::Scheduler;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// Why a KS property request failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KsError {
    /// `ERROR_MORE_DATA`: the data buffer was too small; this many bytes are needed.
    MoreData(usize),
    /// Any other failure, as an HRESULT (`HRESULT_FROM_WIN32(GetLastError())`).
    Os(u32),
}

/// One open KS filter. `property` is `IOCTL_KS_PROPERTY`: `request` is the property descriptor
/// (`KSPROPERTY`, `KSP_NODE`, `KSPROPERTY_CAMERACONTROL_S`, …), `data` the value buffer, which KS reads for
/// SET and writes for GET. Returns the bytes KS wrote.
pub trait KsDevice: Send + Sync {
    fn property(&self, request: &[u8], data: &mut [u8]) -> std::result::Result<usize, KsError>;
}

/// How a [`Paced`] device spaces its requests.
enum Pace<'a> {
    /// Inside a transport call: the permit covers the first request, [`Permit::pace`] each later one.
    Permit(&'a Permit<'a>),
    /// Outside any backend call (topology probing at enumeration): each request is its own
    /// [`Scheduler::perform`].
    PerRequest(&'a Scheduler),
}

/// The device as one backend call sees it: every KS request after the first waits for its own limiter slot,
/// so the rate cap counts IOCTLs, not trait calls (a PAN + TILT read is two requests, a paired write a get
/// and a set, a range read up to two).
struct Paced<'a, D: KsDevice> {
    dev: &'a D,
    pace: Pace<'a>,
    first: AtomicBool,
}

impl<'a, D: KsDevice> Paced<'a, D> {
    fn new(dev: &'a D, pace: Pace<'a>) -> Self {
        Paced { dev, pace, first: AtomicBool::new(true) }
    }
}

impl<D: KsDevice> KsDevice for Paced<'_, D> {
    fn property(&self, request: &[u8], data: &mut [u8]) -> std::result::Result<usize, KsError> {
        match self.pace {
            Pace::Permit(permit) => {
                if !self.first.swap(false, Ordering::Relaxed) {
                    permit.pace();
                }
                self.dev.property(request, data)
            }
            Pace::PerRequest(scheduler) => scheduler.perform(|| self.dev.property(request, data)),
        }
    }
}

fn fail(e: KsError, context: impl Into<String>) -> BackendError {
    let code = match e {
        KsError::MoreData(_) => ks::E_MORE_DATA,
        KsError::Os(hr) => hr,
    };
    if ks::is_gone(code) { BackendError::Gone } else { BackendError::Io { code: code as i64, context: context.into() } }
}

fn unsupported(what: impl Into<String>) -> BackendError {
    BackendError::Unsupported(what.into())
}

/// Upper bound for a property description; real ones are under 100 bytes.
const MAX_DESCRIPTION: usize = 64 * 1024;

/// A BASICSUPPORT / DEFAULTVALUES reply: the 40-byte `KSPROPERTY_DESCRIPTION` first, then the whole thing
/// at the `DescriptionSize` it announces (the two-call pattern `IAMCameraControl::GetRange` uses).
fn described<D: KsDevice>(dev: &D, request: &[u8]) -> std::result::Result<Vec<u8>, KsError> {
    let mut head = [0u8; ks::DESCRIPTION_SIZE];
    let size = match dev.property(request, &mut head) {
        Ok(n) if n < ks::DESCRIPTION_SIZE => return Ok(head[..n].to_vec()),
        Ok(_) => ks::description_size(&head).unwrap_or(0),
        Err(KsError::MoreData(n)) => n,
        Err(e) => return Err(e),
    };
    if size <= ks::DESCRIPTION_SIZE || size > MAX_DESCRIPTION {
        return Ok(head.to_vec());
    }
    let mut full = vec![0u8; size];
    let n = dev.property(request, &mut full)?;
    full.truncate(n.clamp(ks::DESCRIPTION_SIZE, size));
    Ok(full)
}

/// The first selector the unit's bmControls declares (bit n ↔ selector n + 1), used to probe a node.
fn first_selector(bm_controls: &[u8]) -> u32 {
    bm_controls
        .iter()
        .enumerate()
        .find(|(_, byte)| **byte != 0)
        .map(|(i, byte)| i as u32 * 8 + byte.trailing_zeros() + 1)
        .unwrap_or(1)
}

/// Whether topology node `node` carries the property set `guid`.
///
/// Asks for the size of a real selector first (the very request `xu_get(Len)` sends): KS routes a node
/// request through that node's own property table, so only the unit's node can answer it. A selector that
/// cannot be read falls back to `KSPROPERTY_TYPE_SETSUPPORT`.
fn node_serves<D: KsDevice>(dev: &D, guid: &Guid, selector: u32, node: u32) -> bool {
    let size_probe = ks::node_property(guid, selector, ks::KSPROPERTY_TYPE_GET, node);
    if matches!(dev.property(&size_probe, &mut []), Ok(_) | Err(KsError::MoreData(_))) {
        return true;
    }
    let set_support = ks::node_property(guid, 0, ks::KSPROPERTY_TYPE_SETSUPPORT, node);
    dev.property(&set_support, &mut []).is_ok()
}

fn node_types<D: KsDevice>(dev: &D) -> std::result::Result<Vec<Guid>, KsError> {
    let request = ks::property(&ks::KSPROPSETID_TOPOLOGY, ks::KSPROPERTY_TOPOLOGY_NODES, ks::KSPROPERTY_TYPE_GET);
    let mut buf = vec![0u8; 1024];
    let n = match dev.property(&request, &mut buf) {
        Ok(n) => n,
        Err(KsError::MoreData(need)) if need > buf.len() && need <= MAX_DESCRIPTION => {
            buf = vec![0u8; need];
            dev.property(&request, &mut buf)?
        }
        Err(e) => return Err(e),
    };
    Ok(ks::parse_node_types(&buf[..n.min(buf.len())]).unwrap_or_default())
}

/// A descriptor extension unit and the KS topology node that serves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XuNode {
    pub unit_id: u8,
    pub guid: String,
    pub node: u32,
}

/// Maps each extension unit of the descriptor to its KS node **by GUID**. KS node IDs are indexes into
/// the filter's node list, not UVC unit IDs, and Microsoft documents no relation between the two.
/// Units sharing a GUID are paired with matching nodes in order. Units no node answers for are left out.
pub fn resolve_xu_nodes<D: KsDevice>(dev: &D, topology: &Topology) -> Vec<XuNode> {
    if topology.extension_units.is_empty() {
        return Vec::new();
    }
    let Ok(types) = node_types(dev) else { return Vec::new() };
    let mut candidates: Vec<u32> =
        types.iter().enumerate().filter(|(_, t)| **t == ks::KSNODETYPE_DEV_SPECIFIC).map(|(i, _)| i as u32).collect();
    if candidates.is_empty() {
        candidates = (0..types.len() as u32).collect();
    }
    let mut out: Vec<XuNode> = Vec::new();
    for xu in &topology.extension_units {
        let Some(guid) = Guid::parse(&xu.guid) else { continue };
        let selector = first_selector(&xu.bm_controls);
        let free = candidates.iter().copied().filter(|n| out.iter().all(|x| x.node != *n));
        if let Some(node) = free.into_iter().find(|n| node_serves(dev, &guid, selector, *n)) {
            out.push(XuNode { unit_id: xu.id, guid: xu.guid.to_ascii_lowercase(), node });
        }
    }
    out
}

const PANTILT_UNKNOWN: u8 = 0;
/// `KSPROPERTY_CAMERACONTROL_PANTILT` works and agrees with PAN / TILT: one request, arc-seconds.
const PANTILT_COMBINED: u8 = 1;
/// Separate `KSPROPERTY_CAMERACONTROL_PAN` and `_TILT`, whole degrees.
const PANTILT_SEPARATE: u8 = 2;

/// A camera's control interface over Kernel Streaming.
///
/// `Send + Sync` without any COM: the device is a kernel file handle, valid on every thread, and the only
/// state is an atomic and a once-cell. See the module docs of [`super`] for why no `IKsControl` is involved.
///
/// Issues no request on its own: construction sends nothing, and every request comes from a
/// [`ControlBackend`] method (which needs the transport's [`Permit`]). Keep it that way: no public method
/// here may reach the device.
pub struct KsBackend<D: KsDevice> {
    dev: D,
    topology: Topology,
    /// Resolved on the first extension-unit request, inside the scheduler (see [`resolve_xu_nodes`]).
    xu_nodes: OnceLock<Vec<XuNode>>,
    pantilt: AtomicU8,
}

impl<D: KsDevice> KsBackend<D> {
    /// Wraps an open filter. The KS node of each extension unit in `topology` is resolved lazily, on the
    /// first `xu_get` / `xu_set`, so those probes are paced like every other request.
    pub fn new(dev: D, topology: &Topology) -> Self {
        KsBackend { dev, topology: topology.clone(), xu_nodes: OnceLock::new(), pantilt: AtomicU8::new(PANTILT_UNKNOWN) }
    }

    /// The extension units matched to a KS node (diagnostics). `None` until the first extension-unit request.
    pub fn xu_nodes(&self) -> Option<&[XuNode]> {
        self.xu_nodes.get().map(Vec::as_slice)
    }

    #[cfg(test)]
    fn device(&self) -> &D {
        &self.dev
    }

    fn ops<'a>(&'a self, permit: &'a Permit<'a>) -> Ops<'a, D> {
        Ops { dev: Paced::new(&self.dev, Pace::Permit(permit)), pantilt: &self.pantilt }
    }

    fn node_of(&self, ops: &Ops<'_, D>, unit: &ExtensionUnit) -> Result<(Guid, u32)> {
        let nodes = self.xu_nodes.get_or_init(|| resolve_xu_nodes(&ops.dev, &self.topology));
        let guid = unit.guid.to_ascii_lowercase();
        let node = nodes.iter().find(|x| x.unit_id == unit.id && x.guid == guid).map(|x| x.node);
        match (Guid::parse(&guid), node) {
            (Some(g), Some(n)) => Ok((g, n)),
            _ => Err(BackendError::NoUnit(format!("extension unit {} ({}): no KS node answers for its GUID", unit.id, unit.guid))),
        }
    }
}

/// The request logic of one backend call, over a [`Paced`] device.
struct Ops<'a, D: KsDevice> {
    dev: Paced<'a, D>,
    pantilt: &'a AtomicU8,
}

impl<D: KsDevice> Ops<'_, D> {
    fn get_control(&self, set: PropSet, id: u32, what: &str) -> Result<ControlValue> {
        let request = ks::control(set.guid(), id, ks::KSPROPERTY_TYPE_GET, ControlValue::default());
        let mut data = request;
        let n = self.dev.property(&request, &mut data).map_err(|e| fail(e, format!("KS get {what}")))?;
        // 36 = the struct without its tail padding.
        if n < 36 {
            return Err(BackendError::ShortRead { expected: ks::CONTROL_SIZE, got: n });
        }
        ks::parse_control(&data).ok_or(BackendError::ShortRead { expected: ks::CONTROL_SIZE, got: n })
    }

    fn set_control(&self, set: PropSet, id: u32, value: ControlValue, what: &str) -> Result<()> {
        let request = ks::control(set.guid(), id, ks::KSPROPERTY_TYPE_SET, value);
        let mut data = request;
        self.dev.property(&request, &mut data).map(|_| ()).map_err(|e| fail(e, format!("KS set {what}")))
    }

    fn basic_support(&self, set: PropSet, id: u32, what: &str) -> Result<BasicSupport> {
        let request = ks::control(set.guid(), id, ks::KSPROPERTY_TYPE_BASICSUPPORT, ControlValue::default());
        let reply = described(&self.dev, &request).map_err(|e| fail(e, format!("KS range of {what}")))?;
        ks::parse_basic_support(&reply).ok_or(BackendError::ShortRead { expected: ks::DESCRIPTION_SIZE, got: reply.len() })
    }

    /// One bound of a LONG property's range, or `Unsupported` when the driver did not report it.
    fn range_field(&self, set: PropSet, id: u32, query: Query, what: &str) -> Result<i32> {
        let bs = self.basic_support(set, id, what)?;
        let field = match query {
            Query::Min => bs.min,
            Query::Max => bs.max,
            Query::Res => bs.step.map(|s| convert::clamp_i32(s as i64)),
            Query::Def => bs.default,
            _ => None,
        };
        field.ok_or_else(|| unsupported(format!("{query:?} of {what}: not in the driver's property description")))
    }

    fn value_get(&self, m: &Mapping, set: PropSet, id: u32, scale: Scale, auto_paired: bool, query: Query) -> Result<Vec<i64>> {
        match query {
            Query::Cur => Ok(vec![scale.to_uvc(self.get_control(set, id, m.id)?.value)]),
            Query::Min | Query::Max | Query::Def => Ok(vec![scale.to_uvc(self.range_field(set, id, query, m.id)?)]),
            Query::Res => match scale {
                Scale::Identity => Ok(vec![self.range_field(set, id, query, m.id)? as i64]),
                // KS steps are whole stops, which is not a constant step in 100 µs units. 1 is the finest
                // UVC step; every write is rounded to the nearest stop anyway.
                Scale::Exposure => self.range_field(set, id, Query::Min, m.id).map(|_| vec![1]),
            },
            Query::Info => {
                let access = self.basic_support(set, id, m.id)?.access;
                let auto_now = auto_paired && self.get_control(set, id, m.id).is_ok_and(|v| v.is_auto());
                Ok(vec![convert::info_byte(access, auto_now) as i64])
            }
            Query::Len => Err(unsupported(format!("GET_LEN of {}", m.id))),
        }
    }

    fn value_set(&self, m: &Mapping, set: PropSet, id: u32, scale: Scale, auto_paired: bool, uvc: i64) -> Result<()> {
        // A paired property keeps whatever auto state it is in: writing exposure while auto exposure is on
        // must not silently switch it to manual (on macOS the device rejects that write).
        let auto = auto_paired && self.get_control(set, id, m.id).is_ok_and(|v| v.is_auto());
        let flags = if auto { ks::FLAGS_AUTO } else { ks::FLAGS_MANUAL };
        self.set_control(set, id, ControlValue { value: scale.from_uvc(uvc), flags, ..Default::default() }, m.id)
    }

    fn auto_get(&self, m: &Mapping, set: PropSet, id: u32, style: AutoStyle, query: Query) -> Result<Vec<i64>> {
        let cur = self.get_control(set, id, m.id)?;
        match (query, style) {
            (Query::Cur, AutoStyle::Toggle) => Ok(vec![cur.is_auto() as i64]),
            (Query::Cur, AutoStyle::AeMode) => Ok(vec![convert::ae_mode_from_flags(cur.flags)]),
            (Query::Res, AutoStyle::AeMode) => Ok(vec![convert::ae_modes_from_capabilities(cur.capabilities)]),
            (Query::Info, _) => {
                let settable = cur.capabilities & ks::FLAGS_AUTO != 0;
                Ok(vec![0x01 | ((settable as i64) << 1)])
            }
            _ => Err(unsupported(format!("{query:?} of {}: KS exposes it only as a flag", m.id))),
        }
    }

    fn auto_set(&self, m: &Mapping, set: PropSet, id: u32, style: AutoStyle, uvc: i64) -> Result<()> {
        let auto = match style {
            AutoStyle::Toggle => uvc != 0,
            AutoStyle::AeMode => convert::ae_mode_is_auto(uvc),
        };
        // The flag travels with a value; send the current one back so only the mode changes.
        let value = self.get_control(set, id, m.id).map(|v| v.value).unwrap_or(0);
        let flags = if auto { ks::FLAGS_AUTO } else { ks::FLAGS_MANUAL };
        self.set_control(set, id, ControlValue { value, flags, ..Default::default() }, m.id)
    }

    fn pan_and_tilt(&self) -> Result<(ControlValue, ControlValue)> {
        Ok((
            self.get_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN, "pan")?,
            self.get_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_TILT, "tilt")?,
        ))
    }

    /// Decides once whether the combined PANTILT property can be trusted.
    ///
    /// Microsoft documents PANTILT in arc-seconds (the UVC unit, lossless and one request for both axes)
    /// but not whether usbvideo.sys implements it. It is used only if it answers *and* agrees with the
    /// long-established PAN / TILT properties (degrees) to within a degree; a camera resting at 0/0 cannot
    /// prove that, so the question stays open and the separate properties are used meanwhile.
    fn pantilt_mode(&self) -> u8 {
        let known = self.pantilt.load(Ordering::Relaxed);
        if known != PANTILT_UNKNOWN {
            return known;
        }
        let Ok(both) = self.get_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PANTILT, "pantilt") else {
            self.pantilt.store(PANTILT_SEPARATE, Ordering::Relaxed);
            return PANTILT_SEPARATE;
        };
        let Ok((pan, tilt)) = self.pan_and_tilt() else {
            self.pantilt.store(PANTILT_COMBINED, Ordering::Relaxed);
            return PANTILT_COMBINED;
        };
        if (both.value, both.value2, pan.value, tilt.value) == (0, 0, 0, 0) {
            return PANTILT_SEPARATE;
        }
        let close = |arc: i32, degrees: i32| (arc as i64 - convert::degrees_to_arc_seconds(degrees)).abs() < convert::ARC_SECONDS_PER_DEGREE;
        let mode = if close(both.value, pan.value) && close(both.value2, tilt.value) { PANTILT_COMBINED } else { PANTILT_SEPARATE };
        self.pantilt.store(mode, Ordering::Relaxed);
        mode
    }

    fn pantilt_get(&self, query: Query) -> Result<Vec<i64>> {
        let (pan, tilt) = (ks::KSPROPERTY_CAMERACONTROL_PAN, ks::KSPROPERTY_CAMERACONTROL_TILT);
        match query {
            Query::Cur => {
                if self.pantilt_mode() == PANTILT_COMBINED {
                    let v = self.get_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PANTILT, "pantilt")?;
                    return Ok(vec![v.value as i64, v.value2 as i64]);
                }
                let (p, t) = self.pan_and_tilt()?;
                Ok(vec![convert::degrees_to_arc_seconds(p.value), convert::degrees_to_arc_seconds(t.value)])
            }
            // Ranges always come from PAN / TILT: the layout of a two-value BASICSUPPORT reply is undocumented.
            Query::Min | Query::Max | Query::Res | Query::Def => Ok(vec![
                convert::degrees_to_arc_seconds(self.range_field(PropSet::Camera, pan, query, "pan")?),
                convert::degrees_to_arc_seconds(self.range_field(PropSet::Camera, tilt, query, "tilt")?),
            ]),
            Query::Info => Ok(vec![convert::info_byte(self.basic_support(PropSet::Camera, pan, "pan")?.access, false) as i64]),
            Query::Len => Err(unsupported("GET_LEN of pantilt")),
        }
    }

    fn pantilt_set(&self, pan: i64, tilt: i64) -> Result<()> {
        if self.pantilt_mode() == PANTILT_COMBINED {
            let v = ControlValue { value: convert::clamp_i32(pan), value2: convert::clamp_i32(tilt), flags: ks::FLAGS_MANUAL, capabilities: 0 };
            return self.set_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PANTILT, v, "pantilt");
        }
        let axis = |arc: i64| ControlValue { value: convert::arc_seconds_to_degrees(arc), flags: ks::FLAGS_MANUAL, ..Default::default() };
        self.set_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN, axis(pan), "pan")?;
        self.set_control(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_TILT, axis(tilt), "tilt")
    }

}

fn mapping(control: &StandardControl) -> Result<&'static Mapping> {
    convert::lookup(control.id).ok_or_else(|| unsupported(format!("standard control \"{}\" has no KS property", control.id)))
}

impl<D: KsDevice> ControlBackend for KsBackend<D> {
    fn standard_get(&self, permit: &Permit<'_>, control: &StandardControl, query: Query) -> Result<Vec<i64>> {
        let m = mapping(control)?;
        let ops = self.ops(permit);
        match m.kind {
            Kind::Value { set, id, scale, auto_paired } => ops.value_get(m, set, id, scale, auto_paired, query),
            Kind::Auto { set, id, style } => ops.auto_get(m, set, id, style, query),
            Kind::PanTilt => ops.pantilt_get(query),
        }
    }

    fn standard_set(&self, permit: &Permit<'_>, control: &StandardControl, values: &[i64]) -> Result<()> {
        let m = mapping(control)?;
        let ops = self.ops(permit);
        let need = if m.kind == Kind::PanTilt { 2 } else { 1 };
        if values.len() < need {
            return Err(unsupported(format!("{} needs {need} value(s), got {}", m.id, values.len())));
        }
        match m.kind {
            Kind::Value { set, id, scale, auto_paired } => ops.value_set(m, set, id, scale, auto_paired, values[0]),
            Kind::Auto { set, id, style } => ops.auto_set(m, set, id, style, values[0]),
            Kind::PanTilt => ops.pantilt_set(values[0], values[1]),
        }
    }

    fn xu_get(&self, permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, query: Query, len: usize) -> Result<Vec<u8>> {
        let ops = self.ops(permit);
        let dev = &ops.dev;
        let (guid, node) = self.node_of(&ops, unit)?;
        let what = || format!("XU {} selector {selector} {query:?}", unit.guid);
        let request = |flags: u32| ks::node_property(&guid, selector as u32, flags, node);
        match query {
            Query::Cur => {
                let mut data = vec![0u8; len];
                let n = dev.property(&request(ks::KSPROPERTY_TYPE_GET), &mut data).map_err(|e| fail(e, what()))?;
                data.truncate(n);
                Ok(data)
            }
            // GET_LEN: a GET with no buffer fails with ERROR_MORE_DATA and the size the control needs.
            Query::Len => match dev.property(&request(ks::KSPROPERTY_TYPE_GET), &mut []) {
                Err(KsError::MoreData(n)) => Ok((n.min(u16::MAX as usize) as u16).to_le_bytes().to_vec()),
                Ok(_) => Err(unsupported(format!("{}: the driver reported no size", what()))),
                Err(e) => Err(fail(e, what())),
            },
            // GET_INFO: the 4-byte BASICSUPPORT form returns the property's access flags.
            Query::Info => {
                let mut access = [0u8; 4];
                let n = dev.property(&request(ks::KSPROPERTY_TYPE_BASICSUPPORT), &mut access).map_err(|e| fail(e, what()))?;
                if n < 4 {
                    return Err(BackendError::ShortRead { expected: 4, got: n });
                }
                Ok(vec![convert::info_byte(u32::from_le_bytes(access), false)])
            }
            Query::Min | Query::Max | Query::Res => {
                let reply = described(dev, &request(ks::KSPROPERTY_TYPE_BASICSUPPORT)).map_err(|e| fail(e, what()))?;
                let range = ks::parse_xu_range(&reply, len)
                    .ok_or_else(|| unsupported(format!("{}: the driver's description holds no {len}-byte range", what())))?;
                Ok(match query {
                    Query::Min => range.min,
                    Query::Max => range.max,
                    _ => range.step,
                })
            }
            Query::Def => {
                let reply = described(dev, &request(ks::KSPROPERTY_TYPE_DEFAULTVALUES)).map_err(|e| fail(e, what()))?;
                ks::parse_xu_default(&reply, len)
                    .ok_or_else(|| unsupported(format!("{}: the driver's description holds no {len}-byte default", what())))
            }
        }
    }

    fn xu_set(&self, permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, data: &[u8]) -> Result<()> {
        let ops = self.ops(permit);
        let (guid, node) = self.node_of(&ops, unit)?;
        let request = ks::node_property(&guid, selector as u32, ks::KSPROPERTY_TYPE_SET, node);
        let mut payload = data.to_vec();
        ops.dev
            .property(&request, &mut payload)
            .map(|_| ())
            .map_err(|e| fail(e, format!("XU {} selector {selector} SET_CUR", unit.guid)))
    }
}

/// Builds a [`Topology`] from what the KS filter answers, for cameras whose USB descriptor cannot be read.
/// Unit IDs are 0 (unknown; the standard-control path never uses them) and no extension units are listed:
/// KS can confirm a GUID it is asked about but cannot enumerate the GUIDs a device has.
///
/// Sends only GET requests, each through `scheduler` ([`Scheduler::shared`] in production), so probing at
/// enumeration is paced like every other request.
pub fn probe_topology<D: KsDevice>(dev: &D, scheduler: &Scheduler) -> Topology {
    let pantilt = AtomicU8::new(PANTILT_SEPARATE);
    let probe = Ops { dev: Paced::new(dev, Pace::PerRequest(scheduler)), pantilt: &pantilt };
    let (mut camera, mut processing) = (0u32, 0u32);
    for m in &convert::MAPPINGS {
        let present = match m.kind {
            Kind::Value { set, id, .. } => probe.get_control(set, id, m.id).is_ok(),
            Kind::Auto { set, id, .. } => probe.get_control(set, id, m.id).is_ok_and(|v| v.capabilities & ks::FLAGS_AUTO != 0),
            Kind::PanTilt => probe.pan_and_tilt().is_ok(),
        };
        if present {
            match m.unit {
                camdeck_core::control::UnitKind::CameraTerminal => camera |= 1 << m.bit,
                camdeck_core::control::UnitKind::ProcessingUnit => processing |= 1 << m.bit,
            }
        }
    }
    let unit = |bits: u32| (bits != 0).then_some(camdeck_core::topology::UnitInfo { id: 0, bm_controls: bits });
    Topology {
        has_video_control: camera != 0 || processing != 0,
        control_interface: 0,
        camera_terminal: unit(camera),
        processing_unit: unit(processing),
        extension_units: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use camdeck_core::control::{Group, UnitKind, Widget};
    use camdeck_core::transport::Transport;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, LazyLock, Mutex};

    static INSTANT: LazyLock<Scheduler> = LazyLock::new(Scheduler::instant);

    /// A test permit; calls made with it are not scheduled (pacing is tested through a real `Transport`).
    fn p() -> Permit<'static> {
        Permit::for_tests(&INSTANT)
    }

    const INSTA_XU: &str = "faf1672d-b71b-4793-8c91-7b1c9b7f95f8";
    const OTHER_XU: &str = "a29e7641-de04-47e3-8b2b-f4341aff003b";
    const NOT_FOUND: u32 = ks::hresult_from_win32(1168);
    const NOT_CONNECTED: u32 = ks::hresult_from_win32(1167);

    #[derive(Clone, Copy)]
    struct Prop {
        cur: ControlValue,
        min: i32,
        max: i32,
        step: u32,
        default: i32,
    }

    fn prop(value: i32, flags: u32, capabilities: u32, (min, max, step, default): (i32, i32, u32, i32)) -> Prop {
        Prop { cur: ControlValue { value, flags, capabilities, value2: 0 }, min, max, step, default }
    }

    /// A usbvideo.sys stand-in that decodes requests the way KS does: by set, id, flags and node.
    #[derive(Default)]
    struct FakeCamera {
        node_types: Vec<Guid>,
        /// (node, set, selector) → current value.
        xu: Mutex<HashMap<(u32, Guid, u32), Vec<u8>>>,
        props: Mutex<HashMap<(Guid, u32), Prop>>,
        /// Combined PANTILT in arc-seconds per degree of PAN / TILT; `None` = property absent.
        pantilt_scale: Option<i32>,
        unplugged: bool,
        requests: Mutex<Vec<Vec<u8>>>,
    }

    impl FakeCamera {
        fn with_prop(self, set: PropSet, id: u32, p: Prop) -> Self {
            self.props.lock().unwrap().insert((*set.guid(), id), p);
            self
        }

        fn with_xu(self, node: u32, guid: &str, selector: u32, value: &[u8]) -> Self {
            self.xu.lock().unwrap().insert((node, Guid::parse(guid).unwrap(), selector), value.to_vec());
            self
        }

        fn prop(&self, set: PropSet, id: u32) -> ControlValue {
            self.props.lock().unwrap()[&(*set.guid(), id)].cur
        }

        fn description(p: &Prop) -> Vec<u8> {
            let mut b = vec![0u8; 40];
            b[0..4].copy_from_slice(&3u32.to_le_bytes());
            b[4..8].copy_from_slice(&92u32.to_le_bytes());
            b[32..36].copy_from_slice(&2u32.to_le_bytes());
            for v in [ks::KSPROPERTY_MEMBER_RANGES, 16, 1, 0, p.step, 0, p.min as u32, p.max as u32] {
                b.extend(v.to_le_bytes());
            }
            for v in [ks::KSPROPERTY_MEMBER_VALUES, 4, 1, ks::KSPROPERTY_MEMBER_FLAG_DEFAULT, p.default as u32] {
                b.extend(v.to_le_bytes());
            }
            b
        }

        fn reply(data: &mut [u8], bytes: &[u8]) -> std::result::Result<usize, KsError> {
            if data.len() < bytes.len() {
                return Err(KsError::MoreData(bytes.len()));
            }
            data[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    impl KsDevice for FakeCamera {
        fn property(&self, request: &[u8], data: &mut [u8]) -> std::result::Result<usize, KsError> {
            self.requests.lock().unwrap().push(request.to_vec());
            if self.unplugged {
                return Err(KsError::Os(NOT_CONNECTED));
            }
            let set = Guid::from_bytes(request).unwrap();
            let id = u32::from_le_bytes(request[16..20].try_into().unwrap());
            let flags = u32::from_le_bytes(request[20..24].try_into().unwrap());
            let kind = flags & !ks::KSPROPERTY_TYPE_TOPOLOGY;

            if flags & ks::KSPROPERTY_TYPE_TOPOLOGY != 0 {
                assert_eq!(request.len(), ks::KSP_NODE_SIZE, "node requests are KSP_NODE");
                let node = u32::from_le_bytes(request[24..28].try_into().unwrap());
                let mut xu = self.xu.lock().unwrap();
                if kind == ks::KSPROPERTY_TYPE_SETSUPPORT {
                    return if xu.keys().any(|k| k.0 == node && k.1 == set) { Ok(0) } else { Err(KsError::Os(NOT_FOUND)) };
                }
                let Some(value) = xu.get_mut(&(node, set, id)) else { return Err(KsError::Os(NOT_FOUND)) };
                return match kind {
                    ks::KSPROPERTY_TYPE_GET => Self::reply(data, value),
                    ks::KSPROPERTY_TYPE_SET => {
                        *value = data.to_vec();
                        Ok(0)
                    }
                    ks::KSPROPERTY_TYPE_BASICSUPPORT if data.len() == 4 => Self::reply(data, &3u32.to_le_bytes()),
                    ks::KSPROPERTY_TYPE_BASICSUPPORT | ks::KSPROPERTY_TYPE_DEFAULTVALUES => {
                        let n = value.len();
                        let members = if kind == ks::KSPROPERTY_TYPE_BASICSUPPORT { 3 } else { 1 };
                        let mut b = vec![0u8; 40];
                        b[0..4].copy_from_slice(&3u32.to_le_bytes());
                        b[4..8].copy_from_slice(&((56 + members * n) as u32).to_le_bytes());
                        b[32..36].copy_from_slice(&1u32.to_le_bytes());
                        if data.len() == 40 {
                            return Self::reply(data, &b);
                        }
                        for v in [ks::KSPROPERTY_MEMBER_RANGES, n as u32, members as u32, 0] {
                            b.extend(v.to_le_bytes());
                        }
                        for fill in [1u8, 0x10, 0xF0].iter().take(members) {
                            b.extend(std::iter::repeat_n(*fill, n));
                        }
                        Self::reply(data, &b)
                    }
                    _ => Err(KsError::Os(NOT_FOUND)),
                };
            }

            if set == ks::KSPROPSETID_TOPOLOGY && id == ks::KSPROPERTY_TOPOLOGY_NODES {
                let mut b = Vec::new();
                b.extend((8 + 16 * self.node_types.len() as u32).to_le_bytes());
                b.extend((self.node_types.len() as u32).to_le_bytes());
                self.node_types.iter().for_each(|t| b.extend(t.to_bytes()));
                return Self::reply(data, &b);
            }

            assert_eq!(request.len(), ks::CONTROL_SIZE, "filter control requests are KSPROPERTY_CAMERACONTROL_S");
            let mut props = self.props.lock().unwrap();
            if set == ks::PROPSETID_VIDCAP_CAMERACONTROL && id == ks::KSPROPERTY_CAMERACONTROL_PANTILT {
                let Some(scale) = self.pantilt_scale else { return Err(KsError::Os(NOT_FOUND)) };
                let (pan, tilt) = ((set, ks::KSPROPERTY_CAMERACONTROL_PAN), (set, ks::KSPROPERTY_CAMERACONTROL_TILT));
                return match kind {
                    ks::KSPROPERTY_TYPE_GET => {
                        let v = ControlValue { value: props[&pan].cur.value * scale, value2: props[&tilt].cur.value * scale, flags: ks::FLAGS_MANUAL, capabilities: ks::FLAGS_MANUAL };
                        Self::reply(data, &ks::control(&set, id, flags, v))
                    }
                    ks::KSPROPERTY_TYPE_SET => {
                        let v = ks::parse_control(data).unwrap();
                        props.get_mut(&pan).unwrap().cur.value = v.value / scale;
                        props.get_mut(&tilt).unwrap().cur.value = v.value2 / scale;
                        Ok(0)
                    }
                    _ => Err(KsError::Os(NOT_FOUND)),
                };
            }
            let Some(p) = props.get_mut(&(set, id)) else { return Err(KsError::Os(NOT_FOUND)) };
            match kind {
                ks::KSPROPERTY_TYPE_GET => Self::reply(data, &ks::control(&set, id, flags, p.cur)),
                ks::KSPROPERTY_TYPE_SET => {
                    let v = ks::parse_control(data).unwrap();
                    assert_eq!(ks::parse_control(request), Some(v), "request and data carry the same struct");
                    p.cur.value = v.value;
                    p.cur.flags = v.flags;
                    Ok(0)
                }
                ks::KSPROPERTY_TYPE_BASICSUPPORT => {
                    let full = Self::description(p);
                    match data.len() {
                        4 => Self::reply(data, &full[..4]),
                        40 => Self::reply(data, &full[..40]),
                        _ => Self::reply(data, &full),
                    }
                }
                _ => Err(KsError::Os(NOT_FOUND)),
            }
        }
    }

    fn standard(id: &'static str) -> StandardControl {
        let pantilt = id == "pantilt";
        StandardControl {
            id,
            name: id,
            unit: UnitKind::CameraTerminal,
            selector: 0,
            size: if pantilt { 8 } else { 2 },
            value_count: if pantilt { 2 } else { 1 },
            signed: true,
            bit: 0,
            widget: Widget::Slider,
            group: Group::Image,
        }
    }

    fn xu(id: u8, guid: &str, bm_controls: &[u8]) -> ExtensionUnit {
        ExtensionUnit { id, guid: guid.to_string(), num_controls: 8, bm_controls: bm_controls.to_vec() }
    }

    const BOTH: u32 = ks::FLAGS_AUTO | ks::FLAGS_MANUAL;

    /// Node list of a camera whose XUs sit at KS nodes 2 and 3 while their UVC unit IDs are 9 and 4.
    fn two_xu_camera() -> (FakeCamera, Topology) {
        let cam = FakeCamera {
            node_types: vec![ks::PROPSETID_VIDCAP_CAMERACONTROL, ks::PROPSETID_VIDCAP_VIDEOPROCAMP, ks::KSNODETYPE_DEV_SPECIFIC, ks::KSNODETYPE_DEV_SPECIFIC],
            ..Default::default()
        }
        .with_xu(2, OTHER_XU, 1, &[0xAA; 4])
        .with_xu(3, INSTA_XU, 2, &[0x34, 0x12])
        .with_xu(3, INSTA_XU, 30, &[2]);
        let topology = Topology {
            has_video_control: true,
            extension_units: vec![xu(9, INSTA_XU, &[0b0000_0010, 0, 0, 0x20]), xu(4, OTHER_XU, &[1])],
            ..Default::default()
        };
        (cam, topology)
    }

    #[test]
    fn first_selector_follows_bm_controls() {
        assert_eq!(first_selector(&[0b0000_0001]), 1);
        assert_eq!(first_selector(&[0b0000_0010]), 2);
        assert_eq!(first_selector(&[0, 0b0001_0000]), 13);
        assert_eq!(first_selector(&[]), 1);
        assert_eq!(first_selector(&[0, 0]), 1);
    }

    #[test]
    fn extension_units_are_matched_to_nodes_by_guid_not_by_unit_id() {
        let (cam, topology) = two_xu_camera();
        let backend = KsBackend::new(cam, &topology);
        assert_eq!(backend.xu_nodes(), None, "nothing is sent before the first request");
        assert!(backend.device().requests.lock().unwrap().is_empty());
        backend.xu_get(&p(), &topology.extension_units[0], 2, Query::Cur, 2).unwrap();
        assert_eq!(
            backend.xu_nodes().unwrap(),
            &[
                XuNode { unit_id: 9, guid: INSTA_XU.into(), node: 3 },
                XuNode { unit_id: 4, guid: OTHER_XU.into(), node: 2 },
            ]
        );
    }

    #[test]
    fn xu_get_cur_addresses_the_resolved_node_with_a_ksp_node() {
        let (cam, topology) = two_xu_camera();
        let backend = KsBackend::new(cam, &topology);
        let unit = &topology.extension_units[0];
        assert_eq!(backend.xu_get(&p(), unit, 2, Query::Cur, 2).unwrap(), vec![0x34, 0x12]);
        let sent = backend.device().requests.lock().unwrap().last().unwrap().clone();
        assert_eq!(sent, ks::node_property(&Guid::parse(INSTA_XU).unwrap(), 2, ks::KSPROPERTY_TYPE_GET, 3).to_vec());
        // A buffer larger than the control comes back cut to what the device sent.
        assert_eq!(backend.xu_get(&p(), unit, 30, Query::Cur, 8).unwrap(), vec![2]);
    }

    #[test]
    fn xu_len_comes_from_the_more_data_size_probe() {
        let (cam, topology) = two_xu_camera();
        let backend = KsBackend::new(cam, &topology);
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[0], 2, Query::Len, 2).unwrap(), vec![2, 0]);
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[1], 1, Query::Len, 2).unwrap(), vec![4, 0]);
    }

    #[test]
    fn xu_set_then_get_round_trips_and_reaches_only_its_unit() {
        let (cam, topology) = two_xu_camera();
        let backend = KsBackend::new(cam, &topology);
        backend.xu_set(&p(), &topology.extension_units[0], 2, &[0x78, 0x56]).unwrap();
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[0], 2, Query::Cur, 2).unwrap(), vec![0x78, 0x56]);
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[1], 1, Query::Cur, 4).unwrap(), vec![0xAA; 4]);
    }

    #[test]
    fn xu_info_range_and_default() {
        let (cam, topology) = two_xu_camera();
        let backend = KsBackend::new(cam, &topology);
        let unit = &topology.extension_units[0];
        assert_eq!(backend.xu_get(&p(), unit, 2, Query::Info, 1).unwrap(), vec![0x03]);
        assert_eq!(backend.xu_get(&p(), unit, 2, Query::Res, 2).unwrap(), vec![1, 1]);
        assert_eq!(backend.xu_get(&p(), unit, 2, Query::Min, 2).unwrap(), vec![0x10, 0x10]);
        assert_eq!(backend.xu_get(&p(), unit, 2, Query::Max, 2).unwrap(), vec![0xF0, 0xF0]);
        assert_eq!(backend.xu_get(&p(), unit, 2, Query::Def, 2).unwrap(), vec![1, 1]);
        // Asking for a wider range than the driver described is refused, not padded.
        assert!(matches!(backend.xu_get(&p(), unit, 2, Query::Min, 4), Err(BackendError::Unsupported(_))));
    }

    #[test]
    fn unknown_unit_and_unknown_selector_fail_distinctly() {
        let (cam, topology) = two_xu_camera();
        let backend = KsBackend::new(cam, &topology);
        let stranger = xu(7, "00000000-0000-0000-0000-000000000001", &[1]);
        assert!(matches!(backend.xu_get(&p(), &stranger, 1, Query::Cur, 1), Err(BackendError::NoUnit(_))));
        assert!(matches!(backend.xu_set(&p(), &stranger, 1, &[0]), Err(BackendError::NoUnit(_))));
        let err = backend.xu_get(&p(), &topology.extension_units[0], 99, Query::Cur, 1).unwrap_err();
        assert!(matches!(err, BackendError::Io { code, .. } if code == NOT_FOUND as i64), "{err:?}");
    }

    #[test]
    fn units_with_the_same_guid_take_matching_nodes_in_order() {
        let cam = FakeCamera { node_types: vec![ks::KSNODETYPE_DEV_SPECIFIC; 2], ..Default::default() }
            .with_xu(0, INSTA_XU, 1, &[1])
            .with_xu(1, INSTA_XU, 1, &[2]);
        let topology = Topology { extension_units: vec![xu(5, INSTA_XU, &[1]), xu(6, INSTA_XU, &[1])], ..Default::default() };
        let backend = KsBackend::new(cam, &topology);
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[0], 1, Query::Cur, 1).unwrap(), vec![1]);
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[1], 1, Query::Cur, 1).unwrap(), vec![2]);
    }

    #[test]
    fn a_write_only_first_selector_still_resolves_through_set_support() {
        // Selector 1 is declared but absent from the fake (unreadable); selector 3 exists.
        let cam = FakeCamera { node_types: vec![ks::KSNODETYPE_DEV_SPECIFIC], ..Default::default() }.with_xu(0, INSTA_XU, 3, &[9]);
        let topology = Topology { extension_units: vec![xu(9, INSTA_XU, &[0b0000_0101])], ..Default::default() };
        let backend = KsBackend::new(cam, &topology);
        assert_eq!(backend.xu_get(&p(), &topology.extension_units[0], 3, Query::Cur, 1).unwrap(), vec![9]);
        assert_eq!(backend.xu_nodes().map(<[XuNode]>::len), Some(1));
    }

    fn exposure_camera(flags: u32) -> FakeCamera {
        FakeCamera::default().with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_EXPOSURE, prop(-5, flags, BOTH, (-11, -2, 1, -6)))
    }

    #[test]
    fn exposure_is_reported_in_uvc_100_microsecond_units() {
        let backend = KsBackend::new(exposure_camera(ks::FLAGS_MANUAL), &Topology::default());
        let c = standard("exposure");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![313]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Min).unwrap(), vec![5]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Max).unwrap(), vec![2500]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Def).unwrap(), vec![156]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Res).unwrap(), vec![1]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Info).unwrap(), vec![0x03]);
        assert!(matches!(backend.standard_get(&p(), &c, Query::Len), Err(BackendError::Unsupported(_))));
    }

    #[test]
    fn exposure_write_lands_on_the_nearest_stop_and_keeps_manual() {
        let backend = KsBackend::new(exposure_camera(ks::FLAGS_MANUAL), &Topology::default());
        backend.standard_set(&p(), &standard("exposure"), &[100]).unwrap();
        let now = backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_EXPOSURE);
        assert_eq!((now.value, now.flags), (-7, ks::FLAGS_MANUAL));
    }

    #[test]
    fn exposure_write_does_not_switch_auto_exposure_off() {
        let backend = KsBackend::new(exposure_camera(ks::FLAGS_AUTO), &Topology::default());
        backend.standard_set(&p(), &standard("exposure"), &[100]).unwrap();
        assert_eq!(backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_EXPOSURE).flags, ks::FLAGS_AUTO);
        // …and GET_INFO reports "disabled due to automatic mode".
        assert_eq!(backend.standard_get(&p(), &standard("exposure"), Query::Info).unwrap(), vec![0x07]);
    }

    #[test]
    fn ae_mode_reads_and_writes_the_exposure_flag_only() {
        let backend = KsBackend::new(exposure_camera(ks::FLAGS_AUTO), &Topology::default());
        let c = standard("ae-mode");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![2]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Res).unwrap(), vec![3]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Info).unwrap(), vec![0x03]);
        assert!(matches!(backend.standard_get(&p(), &c, Query::Min), Err(BackendError::Unsupported(_))));

        backend.standard_set(&p(), &c, &[1]).unwrap();
        let now = backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_EXPOSURE);
        assert_eq!((now.value, now.flags), (-5, ks::FLAGS_MANUAL), "the exposure value is carried through unchanged");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![1]);

        // Aperture priority (8) is auto as far as exposure time goes; shutter priority (4) is manual.
        backend.standard_set(&p(), &c, &[8]).unwrap();
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![2]);
        backend.standard_set(&p(), &c, &[4]).unwrap();
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![1]);
    }

    #[test]
    fn white_balance_toggle_and_temperature_share_one_property() {
        let cam = FakeCamera::default().with_prop(PropSet::ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE, prop(4600, ks::FLAGS_AUTO, BOTH, (2800, 6500, 10, 4000)));
        let backend = KsBackend::new(cam, &Topology::default());
        assert_eq!(backend.standard_get(&p(), &standard("wb-auto"), Query::Cur).unwrap(), vec![1]);
        assert_eq!(backend.standard_get(&p(), &standard("wb-temp"), Query::Cur).unwrap(), vec![4600]);
        assert_eq!(backend.standard_get(&p(), &standard("wb-temp"), Query::Res).unwrap(), vec![10]);
        backend.standard_set(&p(), &standard("wb-auto"), &[0]).unwrap();
        backend.standard_set(&p(), &standard("wb-temp"), &[5200]).unwrap();
        let now = backend.device().prop(PropSet::ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE);
        assert_eq!((now.value, now.flags), (5200, ks::FLAGS_MANUAL));
        assert!(matches!(backend.standard_get(&p(), &standard("wb-auto"), Query::Def), Err(BackendError::Unsupported(_))));
    }

    #[test]
    fn plain_processing_controls_pass_through() {
        let cam = FakeCamera::default().with_prop(PropSet::ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_BRIGHTNESS, prop(-12, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (-64, 64, 1, 0)));
        let backend = KsBackend::new(cam, &Topology::default());
        let c = standard("brightness");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![-12]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Min).unwrap(), vec![-64]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Max).unwrap(), vec![64]);
        backend.standard_set(&p(), &c, &[20]).unwrap();
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![20]);
        // A control the camera lacks is an OS error with the driver's code, not a panic or a fake value.
        let err = backend.standard_get(&p(), &standard("gain"), Query::Cur).unwrap_err();
        assert!(matches!(err, BackendError::Io { code, .. } if code == NOT_FOUND as i64), "{err:?}");
        assert!(matches!(backend.standard_get(&p(), &standard("lowlight"), Query::Cur), Err(BackendError::Unsupported(_))));
    }

    fn gimbal(pantilt_scale: Option<i32>, pan: i32, tilt: i32) -> FakeCamera {
        FakeCamera { pantilt_scale, ..Default::default() }
            .with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN, prop(pan, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (-145, 145, 1, 0)))
            .with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_TILT, prop(tilt, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (-90, 100, 1, 0)))
    }

    #[test]
    fn pan_tilt_through_separate_properties_is_in_arc_seconds() {
        let backend = KsBackend::new(gimbal(None, 10, -5), &Topology::default());
        let c = standard("pantilt");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![36_000, -18_000]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Min).unwrap(), vec![-522_000, -324_000]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Max).unwrap(), vec![522_000, 360_000]);
        assert_eq!(backend.standard_get(&p(), &c, Query::Res).unwrap(), vec![3600, 3600]);
        backend.standard_set(&p(), &c, &[-72_000, 7_300]).unwrap();
        assert_eq!(backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN).value, -20);
        assert_eq!(backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_TILT).value, 2);
        assert!(matches!(backend.standard_set(&p(), &c, &[1]), Err(BackendError::Unsupported(_))));
    }

    #[test]
    fn combined_pan_tilt_is_used_once_it_agrees_with_the_separate_properties() {
        let backend = KsBackend::new(gimbal(Some(3600), 10, -5), &Topology::default());
        let c = standard("pantilt");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![36_000, -18_000]);
        assert_eq!(backend.pantilt.load(Ordering::Relaxed), PANTILT_COMBINED);
        backend.standard_set(&p(), &c, &[-72_000, 7_200]).unwrap();
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![-72_000, 7_200]);
    }

    #[test]
    fn combined_pan_tilt_in_unexpected_units_is_never_used() {
        // A driver whose PANTILT answers in degrees: writing arc-seconds to it would fling the gimbal.
        let backend = KsBackend::new(gimbal(Some(1), 10, -5), &Topology::default());
        let c = standard("pantilt");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![36_000, -18_000]);
        assert_eq!(backend.pantilt.load(Ordering::Relaxed), PANTILT_SEPARATE);
        backend.standard_set(&p(), &c, &[72_000, 0]).unwrap();
        assert_eq!(backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN).value, 20);
    }

    #[test]
    fn a_centred_gimbal_leaves_the_pan_tilt_question_open() {
        let backend = KsBackend::new(gimbal(Some(1), 0, 0), &Topology::default());
        let c = standard("pantilt");
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![0, 0]);
        assert_eq!(backend.pantilt.load(Ordering::Relaxed), PANTILT_UNKNOWN);
        backend.standard_set(&p(), &c, &[36_000, 0]).unwrap();
        assert_eq!(backend.device().prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN).value, 10);
        assert_eq!(backend.standard_get(&p(), &c, Query::Cur).unwrap(), vec![36_000, 0]);
        assert_eq!(backend.pantilt.load(Ordering::Relaxed), PANTILT_SEPARATE);
    }

    #[test]
    fn an_unplugged_camera_reports_gone() {
        let (cam, topology) = two_xu_camera();
        // Resolve the nodes while plugged in, then pull the cable.
        let plugged = KsBackend::new(cam, &topology);
        plugged.xu_get(&p(), &topology.extension_units[0], 2, Query::Cur, 2).unwrap();
        let KsBackend { dev, topology: t, xu_nodes, pantilt } = plugged;
        let backend = KsBackend { dev: FakeCamera { unplugged: true, ..dev }, topology: t, xu_nodes, pantilt };
        assert!(matches!(backend.xu_get(&p(), &topology.extension_units[0], 2, Query::Cur, 2), Err(BackendError::Gone)));
        assert!(matches!(backend.xu_get(&p(), &topology.extension_units[0], 2, Query::Len, 2), Err(BackendError::Gone)));
        assert!(matches!(backend.xu_set(&p(), &topology.extension_units[0], 2, &[0, 0]), Err(BackendError::Gone)));
        assert!(matches!(backend.standard_get(&p(), &standard("zoom"), Query::Cur), Err(BackendError::Gone)));
        assert!(matches!(backend.standard_set(&p(), &standard("zoom"), &[100]), Err(BackendError::Gone)));
    }

    #[test]
    fn topology_can_be_probed_from_ks_when_the_descriptor_is_unreadable() {
        let cam = exposure_camera(ks::FLAGS_AUTO)
            .with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_ZOOM, prop(100, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (100, 400, 1, 100)))
            .with_prop(PropSet::ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_BRIGHTNESS, prop(0, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (-64, 64, 1, 0)));
        let t = probe_topology(&cam, &INSTANT);
        assert!(t.has_video_control);
        // ae-mode (bit 1), exposure (bit 3), zoom (bit 9); focus-auto needs FOCUS with AUTO capability.
        assert_eq!(t.camera_terminal.map(|u| u.bm_controls), Some((1 << 1) | (1 << 3) | (1 << 9)));
        assert_eq!(t.processing_unit.map(|u| u.bm_controls), Some(1));
        assert!(t.extension_units.is_empty());
        assert!(!probe_topology(&FakeCamera::default(), &INSTANT).has_video_control);
    }

    #[test]
    fn backend_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<KsBackend<FakeCamera>>();
    }

    /// A scheduler that counts limiter reservations (one clock read each) and never waits.
    fn counting_scheduler() -> (Arc<Scheduler>, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        let s = Scheduler::with_clock(
            camdeck_core::transport::RateLimiter::new(0.0, 1_000_000),
            move || {
                c.fetch_add(1, Ordering::SeqCst);
                0.0
            },
            |_| {},
        );
        (Arc::new(s), n)
    }

    #[test]
    fn every_ks_request_gets_its_own_limiter_slot() {
        let (cam, mut topology) = two_xu_camera();
        let cam = FakeCamera { pantilt_scale: Some(1), ..cam }
            .with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_PAN, prop(10, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (-145, 145, 1, 0)))
            .with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_TILT, prop(-5, ks::FLAGS_MANUAL, ks::FLAGS_MANUAL, (-90, 100, 1, 0)))
            .with_prop(PropSet::Camera, ks::KSPROPERTY_CAMERACONTROL_EXPOSURE, prop(-5, ks::FLAGS_AUTO, BOTH, (-11, -2, 1, -6)));
        topology.camera_terminal = Some(camdeck_core::topology::UnitInfo { id: 1, bm_controls: !0 });
        let (sched, slots) = counting_scheduler();
        let t = Transport::with_options(KsBackend::new(cam, &topology), topology.clone(), Default::default(), sched);
        let sent = || t.backend().device().requests.lock().unwrap().len();
        let check = |what: &str| assert_eq!(slots.load(Ordering::SeqCst), sent(), "{what}");

        // PANTILT probe + PAN + TILT, then PAN + TILT again: five requests in one call.
        t.standard_get(&standard("pantilt"), Query::Cur).unwrap();
        assert!(sent() >= 3);
        check("pantilt read");
        // A paired write is a GET of the auto flag, then the SET.
        t.standard_set(&standard("exposure"), &[100]).unwrap();
        check("exposure write");
        // Range: the 40-byte head, then the full description.
        t.standard_get(&standard("exposure"), Query::Min).unwrap();
        check("exposure range");
        // The first XU request resolves the KS nodes, inside the same paced call.
        let before = sent();
        t.xu_get(9, 2, Query::Cur, 2).unwrap();
        assert!(sent() - before > 1, "node resolution sent requests");
        check("first xu_get");
        t.xu_set(9, 2, &[1, 2]).unwrap();
        check("xu_set");
    }
}
