import Foundation
import LocalAuthentication
import Security
import Testing
@testable import HostlerKit

/// The Keychain item of R2.6 (P-9): the status mapping, and the queries the live
/// `MasterPasswordKeychain` makes, recorded through a `SecItem` shim (never the real Keychain).
@Suite @MainActor struct KeychainStatusTests {
    /// Records every `SecItem` call with its query and answers scripted statuses.
    final class RecordingItems: SecItemCalling, @unchecked Sendable {
        enum Call: Equatable {
            case copy(account: String?, returnsData: Bool, silent: Bool)
            case add(account: String?)
            case delete(account: String?)
        }

        private let lock = NSLock()
        private var recorded: [Call] = []
        private var added: [[String: Any]] = []
        var copyStatus: OSStatus = errSecSuccess
        var copyValue: AnyObject?
        var addStatus: OSStatus = errSecSuccess

        var calls: [Call] { lock.withLock { recorded } }
        var lastAdd: [String: Any]? { lock.withLock { added.last } }

        func copyMatching(_ query: [String: Any]) -> (OSStatus, AnyObject?) {
            Self.checkBase(query)
            let context = query[kSecUseAuthenticationContext as String] as? LAContext
            lock.withLock {
                recorded.append(.copy(account: query[kSecAttrAccount as String] as? String,
                                      returnsData: query[kSecReturnData as String] as? Bool == true,
                                      silent: context?.interactionNotAllowed == true))
            }
            return (copyStatus, copyValue)
        }

        func add(_ attributes: [String: Any]) -> OSStatus {
            Self.checkBase(attributes)
            lock.withLock {
                recorded.append(.add(account: attributes[kSecAttrAccount as String] as? String))
                added.append(attributes)
            }
            return addStatus
        }

        func delete(_ query: [String: Any]) -> OSStatus {
            Self.checkBase(query)
            lock.withLock {
                recorded.append(.delete(account: query[kSecAttrAccount as String] as? String))
            }
            return errSecSuccess
        }

        static func checkBase(_ query: [String: Any]) {
            #expect(query[kSecAttrService as String] as? String == MasterPasswordKeychain.service)
            #expect(query[kSecUseDataProtectionKeychain as String] as? Bool == true)
            #expect((query[kSecClass as String] as? String) == (kSecClassGenericPassword as String))
        }
    }

    @Test func theProbesStatusMapsToAnAvailability() {
        #expect(KeychainAvailability.of(errSecSuccess) == .available)
        #expect(KeychainAvailability.of(errSecItemNotFound) == .available)
        #expect(KeychainAvailability.of(errSecInteractionNotAllowed) == .available)
        #expect(KeychainAvailability.of(-34018) == .needsSignedApp)
        #expect(KeychainAvailability.of(errSecMissingEntitlement) == .needsSignedApp)
        #expect(KeychainAvailability.of(errSecNotAvailable) == .unavailable(errSecNotAvailable))
        #expect(KeychainAvailability.of(errSecParam) == .unavailable(errSecParam))
    }

    @Test func aReadsStatusMapsToAFailure() {
        #expect(KeychainFailure.of(errSecUserCanceled) == .cancelled)
        #expect(KeychainFailure.of(errSecAuthFailed) == .cancelled)
        #expect(KeychainFailure.of(errSecItemNotFound) == .notFound)
        #expect(KeychainFailure.of(-34018) == .needsSignedApp)
        #expect(KeychainFailure.of(errSecParam) == .failed(errSecParam))
    }

    @Test func availabilityAndHasItemNeverPrompt() {
        let items = RecordingItems()
        let keychain = MasterPasswordKeychain(items: items, hasAccessGroup: { true })
        items.copyStatus = errSecInteractionNotAllowed
        #expect(keychain.availability() == .available)
        #expect(keychain.hasItem(home: "/h"))
        items.copyStatus = errSecItemNotFound
        #expect(!keychain.hasItem(home: "/h"))
        items.copyStatus = -34018
        #expect(keychain.availability() == .needsSignedApp)
        #expect(items.calls == [
            .copy(account: nil, returnsData: false, silent: true),
            .copy(account: "/h", returnsData: false, silent: true),
            .copy(account: "/h", returnsData: false, silent: true),
            .copy(account: nil, returnsData: false, silent: true),
        ])
    }

    /// An ad-hoc build has no access group: Touch ID is not offered, whatever the query says.
    @Test func withoutTheAccessGroupItNeedsTheSignedApp() {
        let items = RecordingItems()
        items.copyStatus = errSecItemNotFound
        let keychain = MasterPasswordKeychain(items: items, hasAccessGroup: { false })
        #expect(keychain.availability() == .needsSignedApp)
        #expect(items.calls.isEmpty)
        // This test binary is not signed with one either.
        #expect(!MasterPasswordKeychain.signedWithAccessGroup())
    }

    @Test func saveDeletesBeforeItAddsWithUserPresence() throws {
        let items = RecordingItems()
        let keychain = MasterPasswordKeychain(items: items, hasAccessGroup: { true })
        try keychain.save(SecretText("correct horse"), home: "/tmp/scratch-home")
        #expect(items.calls == [.delete(account: "/tmp/scratch-home"),
                                .add(account: "/tmp/scratch-home")])
        let added = try #require(items.lastAdd)
        #expect(added[kSecAttrAccessControl as String] != nil)
        #expect(added[kSecAttrSynchronizable as String] as? Bool == false)
        // The buffer handed to the Keychain is overwritten once the add returned.
        let data = try #require(added[kSecValueData as String] as? NSData)
        #expect((data as Data).allSatisfy { $0 == 0 })
        #expect(data.length == "correct horse".utf8.count)
    }

    @Test func aFailedAddThrowsItsStatus() {
        let items = RecordingItems()
        items.addStatus = -34018
        let keychain = MasterPasswordKeychain(items: items, hasAccessGroup: { true })
        #expect(throws: KeychainFailure.needsSignedApp) {
            try keychain.save(SecretText("x"), home: "/h")
        }
    }

    @Test func readAsksForTheDataAndCopiesIt() async throws {
        let items = RecordingItems()
        let buffer = NSData(data: Data("correct horse".utf8))
        items.copyValue = buffer
        let keychain = MasterPasswordKeychain(items: items, hasAccessGroup: { true })
        let value = try await keychain.read(home: "/h", reason: "unlock")
        #expect(value == SecretText("correct horse"))
        #expect(items.calls == [.copy(account: "/h", returnsData: true, silent: false)])
        // The Keychain's own buffer is overwritten after the copy (best effort).
        #expect((buffer as Data).allSatisfy { $0 == 0 })
    }

    @Test func aCancelledReadThrowsCancelled() async {
        let items = RecordingItems()
        items.copyStatus = errSecUserCanceled
        let keychain = MasterPasswordKeychain(items: items, hasAccessGroup: { true })
        await #expect(throws: KeychainFailure.cancelled) {
            _ = try await keychain.read(home: "/h", reason: "unlock")
        }
    }
}
