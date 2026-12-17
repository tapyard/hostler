import Foundation
import LocalAuthentication
import Security

/// Whether this copy of the app can keep the master password in the Keychain (spec §9.6, plan
/// R2.6): only a Developer ID build whose signature carries the access group can.
public enum KeychainAvailability: Equatable, Sendable {
    case available
    /// `errSecMissingEntitlement`: an ad-hoc build, which has no keychain access group.
    case needsSignedApp
    /// Any other status of the probe: Touch ID is not offered.
    case unavailable(OSStatus)

    /// The probe's status as an availability (P-9): a found item, no item, or an item that
    /// would need a prompt all prove the keychain answers.
    public static func of(_ status: OSStatus) -> KeychainAvailability {
        switch status {
        case errSecSuccess, errSecItemNotFound, errSecInteractionNotAllowed: .available
        case errSecMissingEntitlement: .needsSignedApp
        default: .unavailable(status)
        }
    }
}

/// Why a Keychain call did not give the password.
public enum KeychainFailure: Error, Equatable, Sendable {
    /// The person cancelled the system sheet or gave no finger: nothing changes (R2.6 (4)).
    case cancelled
    case notFound
    case needsSignedApp
    case failed(OSStatus)

    public static func of(_ status: OSStatus) -> KeychainFailure {
        switch status {
        case errSecUserCanceled, errSecAuthFailed: .cancelled
        case errSecItemNotFound: .notFound
        case errSecMissingEntitlement: .needsSignedApp
        default: .failed(status)
        }
    }
}

/// The three `SecItem` calls, behind a protocol so a test records the queries instead of
/// touching the real Keychain.
public protocol SecItemCalling: Sendable {
    func copyMatching(_ query: [String: Any]) -> (OSStatus, AnyObject?)
    func add(_ attributes: [String: Any]) -> OSStatus
    func delete(_ query: [String: Any]) -> OSStatus
}

/// The system's `SecItem*` functions.
public struct SystemSecItems: SecItemCalling {
    public init() {}

    public func copyMatching(_ query: [String: Any]) -> (OSStatus, AnyObject?) {
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        return (status, result)
    }

    public func add(_ attributes: [String: Any]) -> OSStatus {
        SecItemAdd(attributes as CFDictionary, nil)
    }

    public func delete(_ query: [String: Any]) -> OSStatus {
        SecItemDelete(query as CFDictionary)
    }
}

/// Where the app keeps the master password for Touch ID (R2.6). One item per hostler home;
/// tests use a fake, and hosted tests never reach the real Keychain.
@MainActor
public protocol MasterPasswordStoring: AnyObject {
    /// A non-interactive probe; never prompts.
    func availability() -> KeychainAvailability
    /// Whether an item exists for `home`; never prompts.
    func hasItem(home: String) -> Bool
    /// Replaces `home`'s item with `password`, readable only after user presence.
    func save(_ password: SecretText, home: String) throws(KeychainFailure)
    /// Asks for Touch ID (or the login password) with `reason`, then reads the password.
    func read(home: String, reason: String) async throws(KeychainFailure) -> SecretText
    func delete(home: String)
}

/// The data protection keychain's generic-password item of R2.6: service
/// `io.github.tapyard.hostler.master-password`, account = the hostler home, user presence, this
/// device only, never synced, the app's default access group.
@MainActor
public final class MasterPasswordKeychain: MasterPasswordStoring {
    public nonisolated static let service = "io.github.tapyard.hostler.master-password"

    private let items: any SecItemCalling
    private let hasAccessGroup: () -> Bool

    /// - Parameter hasAccessGroup: whether this binary's signature carries a
    ///   `keychain-access-groups` entitlement.
    public init(items: any SecItemCalling = SystemSecItems(),
                hasAccessGroup: @escaping () -> Bool = MasterPasswordKeychain.signedWithAccessGroup) {
        self.items = items
        self.hasAccessGroup = hasAccessGroup
    }

    /// Reads this process's own `keychain-access-groups` entitlement. Measured on macOS 26 from an
    /// ad-hoc binary: a data protection query answers `errSecItemNotFound`, and only the add
    /// fails with `errSecMissingEntitlement`, so the query alone cannot tell an ad-hoc build.
    public nonisolated static func signedWithAccessGroup() -> Bool {
        guard let task = SecTaskCreateFromSelf(nil) else { return false }
        let groups = SecTaskCopyValueForEntitlement(task, "keychain-access-groups" as CFString, nil)
        return (groups as? [String])?.isEmpty == false
    }

    nonisolated static func base(home: String?) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecUseDataProtectionKeychain as String: true,
        ]
        if let home { query[kSecAttrAccount as String] = home }
        return query
    }

    /// An attribute query that may not prompt (P-9).
    nonisolated static func silentQuery(home: String?) -> [String: Any] {
        let context = LAContext()
        context.interactionNotAllowed = true
        var query = base(home: home)
        query[kSecReturnAttributes as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        query[kSecUseAuthenticationContext as String] = context
        return query
    }

    public func availability() -> KeychainAvailability {
        guard hasAccessGroup() else { return .needsSignedApp }
        let (status, _) = items.copyMatching(Self.silentQuery(home: nil))
        let availability = KeychainAvailability.of(status)
        if case .unavailable(let status) = availability {
            Log.ui.error("keychain: unavailable, status \(status, privacy: .public)")
        }
        return availability
    }

    public func hasItem(home: String) -> Bool {
        let (status, _) = items.copyMatching(Self.silentQuery(home: home))
        return status == errSecSuccess || status == errSecInteractionNotAllowed
    }

    public func save(_ password: SecretText, home: String) throws(KeychainFailure) {
        var accessError: Unmanaged<CFError>?
        guard let access = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .userPresence, &accessError)
        else {
            accessError?.release()
            throw .failed(errSecParam)
        }
        // An update cannot change the access control, and an add over an item fails.
        _ = items.delete(Self.base(home: home))
        let data = password.withBytes { NSMutableData(bytes: $0.baseAddress, length: $0.count) }
        defer { _ = memset_s(data.mutableBytes, data.length, 0, data.length) }
        var attributes = Self.base(home: home)
        attributes[kSecAttrAccessControl as String] = access
        attributes[kSecAttrSynchronizable as String] = false
        attributes[kSecValueData as String] = data
        let status = items.add(attributes)
        guard status == errSecSuccess else { throw KeychainFailure.of(status) }
    }

    public func read(home: String, reason: String) async throws(KeychainFailure) -> SecretText {
        let items = items
        // Off the main actor: the call blocks while the system sheet is up.
        let result: Result<SecretText, KeychainFailure> = await Task.detached {
            let context = LAContext()
            context.localizedReason = reason
            var query = Self.base(home: home)
            query[kSecReturnData as String] = true
            query[kSecMatchLimit as String] = kSecMatchLimitOne
            query[kSecUseAuthenticationContext as String] = context
            let (status, value) = items.copyMatching(query)
            guard status == errSecSuccess else { return .failure(KeychainFailure.of(status)) }
            guard let data = value as? NSData else { return .failure(.failed(errSecDecode)) }
            let secret = SecretText(copying: UnsafeRawBufferPointer(start: data.bytes,
                                                                    count: data.length))
            // Best effort: the buffer the Keychain handed over is overwritten after the copy.
            if data.length > 0 {
                _ = memset_s(UnsafeMutableRawPointer(mutating: data.bytes), data.length, 0,
                             data.length)
            }
            return .success(secret)
        }.value
        return try result.get()
    }

    public func delete(home: String) {
        let status = items.delete(Self.base(home: home))
        if status != errSecSuccess, status != errSecItemNotFound {
            Log.ui.error("keychain: delete failed, status \(status, privacy: .public)")
        }
    }
}
