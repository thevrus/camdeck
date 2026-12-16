//! A camera as the core sees it: `DeviceInfo` + an opened backend behind the guarded transport.
//! Platform-neutral half of `Sources/UVCKit/UVCDevice.swift` (no IOKit, no USB link).

use crate::backend::{BackendError, ControlBackend, DeviceInfo, Query, Result};
use crate::control::{self, ControlState, StandardControl, UnitKind};
use crate::profile::{self, DeviceProfile, ProfileControl};
use crate::transport::{self, Scheduler, Transport};
use std::sync::Arc;

pub struct Device<B: ControlBackend> {
    info: DeviceInfo,
    available_controls: Vec<StandardControl>,
    profile: DeviceProfile,
    transport: Transport<B>,
}

impl<B: ControlBackend> Device<B> {
    /// Bundled profile for the camera (or the generic one), default forbidden list, shared scheduler.
    pub fn new(info: DeviceInfo, backend: B) -> Self {
        let profile = profile::profile(info.vendor_id, info.product_id);
        let transport = Transport::new(backend, info.topology.clone());
        Self::assemble(info, profile, transport)
    }

    /// Like [`Device::new`], with the user's own profiles (Swift `DeviceProfile.all = user + bundled`): the
    /// profile is the first user profile matching the camera, else the bundled one, else the generic one,
    /// and every forbidden selector the user profiles declare is added to the default list.
    pub fn with_profiles(info: DeviceInfo, backend: B, user_profiles: &[DeviceProfile]) -> Self {
        let profile = profile::find(user_profiles, info.vendor_id, info.product_id)
            .cloned()
            .unwrap_or_else(|| profile::profile(info.vendor_id, info.product_id));
        let forbidden = transport::forbidden_from_profiles(user_profiles);
        let transport = Transport::with_options(backend, info.topology.clone(), forbidden, Scheduler::shared());
        Self::assemble(info, profile, transport)
    }

    /// Explicit profile and transport (test schedulers, extra forbidden selectors).
    /// Fails with `InvalidArgument` unless the transport was built from `info.topology`: unit ids are resolved
    /// from the transport's topology, and the guard checks against it too.
    pub fn with_transport(info: DeviceInfo, profile: DeviceProfile, transport: Transport<B>) -> Result<Self> {
        if info.topology != *transport.topology() {
            return Err(BackendError::InvalidArgument(format!(
                "{}: transport topology differs from the device's descriptor",
                info.name
            )));
        }
        Ok(Self::assemble(info, profile, transport))
    }

    /// Like [`Device::new`] but with a caller-chosen scheduler.
    pub fn with_scheduler(info: DeviceInfo, backend: B, scheduler: Arc<Scheduler>) -> Self {
        let profile = profile::profile(info.vendor_id, info.product_id);
        let transport = Transport::with_options(backend, info.topology.clone(), Default::default(), scheduler);
        Self::assemble(info, profile, transport)
    }

    fn assemble(info: DeviceInfo, profile: DeviceProfile, transport: Transport<B>) -> Self {
        let available_controls = control::available_controls(transport.topology());
        Self { info, available_controls, profile, transport }
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub fn available_controls(&self) -> &[StandardControl] {
        &self.available_controls
    }

    pub fn profile(&self) -> &DeviceProfile {
        &self.profile
    }

    pub fn transport(&self) -> &Transport<B> {
        &self.transport
    }

    // MARK: Typed standard controls

    fn unit_id(&self, c: &StandardControl) -> Option<u8> {
        let t = self.transport.topology();
        match c.unit {
            UnitKind::CameraTerminal => t.camera_terminal.map(|u| u.id),
            UnitKind::ProcessingUnit => t.processing_unit.map(|u| u.id),
        }
    }

    fn require_unit(&self, c: &StandardControl) -> Result<()> {
        self.unit_id(c).map(|_| ()).ok_or_else(|| BackendError::NoUnit(c.name.to_string()))
    }

    pub fn read(&self, c: &StandardControl, query: Query) -> Result<Vec<i64>> {
        self.require_unit(c)?;
        let v = self.transport.standard_get(c, query)?;
        if v.len() < c.value_count {
            return Err(BackendError::ShortRead { expected: c.value_count, got: v.len() });
        }
        Ok(v)
    }

    /// Missing values are written as zero and extra ones dropped, like the Swift byte encoder.
    pub fn write(&self, c: &StandardControl, values: &[i64]) -> Result<()> {
        self.require_unit(c)?;
        let mut v = values.to_vec();
        v.resize(c.value_count, 0);
        self.transport.standard_set(c, &v)
    }

    /// Reads min/max/res/def/cur/info for every available standard control; failed reads are `None`.
    pub fn read_controls(&self) -> Vec<ControlState> {
        self.available_controls
            .iter()
            .map(|c| ControlState {
                control: c.clone(),
                min: self.read(c, Query::Min).ok(),
                max: self.read(c, Query::Max).ok(),
                res: self.read(c, Query::Res).ok(),
                def: self.read(c, Query::Def).ok(),
                cur: self.read(c, Query::Cur).ok(),
                info: self.transport.standard_get(c, Query::Info).ok().and_then(|v| v.first().map(|&b| b as u8)),
            })
            .collect()
    }

    // MARK: Profile controls

    fn profile_unit(&self, c: &ProfileControl) -> Option<u8> {
        self.transport.topology().extension_unit_by_guid(&self.profile.guid_for(&c.unit)).map(|u| u.id)
    }

    /// Whether this device's descriptor has the unit the control needs.
    pub fn supports(&self, c: &ProfileControl) -> bool {
        self.profile_unit(c).is_some()
    }

    fn selector(c: &ProfileControl) -> Result<u8> {
        u8::try_from(c.selector).map_err(|_| BackendError::Unsupported(format!("{}: selector {} out of range", c.id, c.selector)))
    }

    /// Bytes to transfer for a profile control: the encoding's fixed size, or GET_LEN when the device decides.
    fn profile_length(&self, c: &ProfileControl, unit: u8, selector: u8) -> Result<usize> {
        match c.encoding.size() {
            Some(n) => Ok(n),
            None => self.transport.xu_len(unit, selector),
        }
    }

    /// Reads one profile control; returns the normalized wire value.
    pub fn read_profile(&self, c: &ProfileControl) -> Result<i64> {
        let unit = self.profile_unit(c).ok_or_else(|| BackendError::NoUnit(c.id.clone()))?;
        let sel = Self::selector(c)?;
        let len = self.profile_length(c, unit, sel)?;
        let b = self.transport.xu_get(unit, sel, Query::Cur, len)?;
        let v = c.encoding.decode(&b).ok_or(BackendError::ShortRead { expected: c.encoding.minimum_count(), got: b.len() })?;
        Ok(c.normalize(v))
    }

    /// Writes one profile control from a wire value, doing read-modify-write when the profile asks for it.
    pub fn write_profile(&self, c: &ProfileControl, wire: i64) -> Result<()> {
        let unit = self.profile_unit(c).ok_or_else(|| BackendError::NoUnit(c.id.clone()))?;
        let sel = Self::selector(c)?;
        let encode = |current: Option<&[u8]>| {
            c.encoding
                .encode(c.normalize(wire), current)
                .ok_or_else(|| BackendError::Unsupported(format!("{}: cannot encode without the current value", c.id)))
        };
        if c.needs_read_modify_write() {
            // read_modify_write rejects a short read, so a device-sized buffer never goes back truncated.
            let len = self.profile_length(c, unit, sel)?;
            self.transport.read_modify_write(unit, sel, len, |cur| encode(Some(cur)))
        } else {
            self.transport.xu_set(unit, sel, &encode(None)?)
        }
    }
}
