import Foundation

/// JSON profiles (docs/profile-schema.md): simple XU scalars/bits, naturalDefaults, forbidden selectors.
/// The first profile matching VID/PID applies, as before.
public struct ProfileDriver: CameraDriver {
    public let name = "Profile"
    public let specificity = 10
    public let profiles: [DeviceProfile]
    public init(profiles: [DeviceProfile]) { self.profiles = profiles }

    public func profile(for d: CameraDescriptor) -> DeviceProfile? {
        profiles.first { $0.matches(vendorID: d.vendorID, productID: d.productID) }
    }

    public func matches(_ d: CameraDescriptor) -> Bool { profile(for: d) != nil }

    public func capabilities(for d: CameraDescriptor, quirks: Set<CameraQuirk>) -> [CapabilityKind: CapabilityFactory] {
        guard let p = profile(for: d) else { return [:] }
        return [.profileControls: { dev in ProfileControls(dev, profile: p) }]
    }

    public var forbiddenSelectors: [ForbiddenSelectorKey] {
        profiles.flatMap { p in p.forbiddenSelectors.map { ForbiddenSelectorKey(guid: p.guid(for: $0.unit), selector: $0.selector) } }
    }
}

/// A device's profile controls: the ones whose extension unit its descriptor has.
public final class ProfileControls: ProfileControlsCapability, @unchecked Sendable {
    public let profile: DeviceProfile
    public let controls: [ProfileControl]
    private let dev: UVCDevice

    public init(_ dev: UVCDevice, profile: DeviceProfile) {
        self.dev = dev; self.profile = profile
        controls = profile.controls.filter { dev.unitID(forGUID: profile.guid(for: $0.unit)) != nil }
    }

    /// Reads one control; returns the normalized wire value.
    public func read(_ c: ProfileControl) throws -> Int {
        let (u, sel) = try address(c)
        let b = try dev.transport.get(unit: u, selector: sel, length: length(c, unit: u, selector: sel))
        guard let v = c.encoding.decode(b) else { throw UVCError.io(-1) }
        return c.normalize(v)
    }

    /// Writes one control from a wire value, as read-modify-write when the profile asks for it.
    public func write(_ c: ProfileControl, wire: Int) throws {
        let (u, sel) = try address(c)
        let encode = { (current: [UInt8]?) throws -> [UInt8] in
            guard let data = c.encoding.encode(c.normalize(wire), current: current) else { throw UVCError.io(-1) }
            return data
        }
        if c.needsReadModifyWrite {
            // readModifyWrite rejects a short read, so a device-sized buffer never goes back truncated.
            try dev.transport.readModifyWrite(unit: u, selector: sel, length: length(c, unit: u, selector: sel), encode)
        } else {
            try dev.transport.set(unit: u, selector: sel, data: encode(nil))
        }
    }

    private func address(_ c: ProfileControl) throws -> (unit: UInt8, selector: UInt8) {
        guard let u = dev.unitID(forGUID: profile.guid(for: c.unit)) else { throw UVCError.noUnit(c.id) }
        return (u, UInt8(c.selector))
    }

    /// The encoding's fixed size, or GET_LEN when the device decides.
    private func length(_ c: ProfileControl, unit u: UInt8, selector sel: UInt8) throws -> Int {
        if let n = c.encoding.size { return n }
        return try dev.transport.length(unit: u, selector: sel)
    }
}
