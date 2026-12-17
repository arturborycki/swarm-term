import CryptoKit
import Foundation
import Security
import UIKit

/// This iPad's SSH key: P-256, made in the Secure Enclave, which signs with it and never gives it
/// out. The Keychain item holds only a blob that this device's Secure Enclave can use.
///
/// Where there is no Secure Enclave (some Simulators), the key itself is in the Keychain.
final class DeviceKey: KeySigner, @unchecked Sendable {
    private enum Kind {
        case enclave(SecureEnclave.P256.Signing.PrivateKey)
        case software(P256.Signing.PrivateKey)
    }

    private let kind: Kind

    private init(_ kind: Kind) {
        self.kind = kind
    }

    var inSecureEnclave: Bool {
        if case .enclave = kind { true } else { false }
    }

    /// Ends the key's line on a host, so a lost iPad's can be found and removed.
    @MainActor static var comment: String { "Swarm on \(UIDevice.current.name)" }

    /// The uncompressed public point, as the Rust side takes it.
    var x963: Data {
        switch kind {
        case .enclave(let key): key.publicKey.x963Representation
        case .software(let key): key.publicKey.x963Representation
        }
    }

    func sign(data: Data) throws -> Data {
        do {
            return switch kind {
            case .enclave(let key): try key.signature(for: data).rawRepresentation
            case .software(let key): try key.signature(for: data).rawRepresentation
            }
        } catch {
            throw SignError.Failed(reason: error.localizedDescription)
        }
    }

    /// The key made on this device earlier, or a new one.
    static func load() throws -> DeviceKey {
        let useEnclave = SecureEnclave.isAvailable
        let account = useEnclave ? "enclave" : "software"
        if let blob = try read(account) {
            return DeviceKey(useEnclave
                ? .enclave(try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: blob))
                : .software(try P256.Signing.PrivateKey(rawRepresentation: blob)))
        }
        guard useEnclave else {
            let key = P256.Signing.PrivateKey()
            try add(account, key.rawRepresentation)
            return DeviceKey(.software(key))
        }
        var error: Unmanaged<CFError>?
        guard let access = SecAccessControlCreateWithFlags(
            nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .privateKeyUsage, &error)
        else { throw error!.takeRetainedValue() }
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
        try add(account, key.dataRepresentation)
        return DeviceKey(.enclave(key))
    }

    // MARK: Keychain

    private static func query(_ account: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: "dev.swarm.mobile.ssh-key", kSecAttrAccount: account]
    }

    private static func read(_ account: String) throws -> Data? {
        var found: CFTypeRef?
        let status = SecItemCopyMatching(query(account).merging([kSecReturnData: true]) { $1 } as CFDictionary, &found)
        // Any other failure must not lead to a new key: hosts know the old one.
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw KeychainError(status: status) }
        return found as? Data
    }

    private static func add(_ account: String, _ blob: Data) throws {
        let item = query(account).merging([
            kSecValueData: blob,
            kSecAttrAccessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]) { $1 }
        let status = SecItemAdd(item as CFDictionary, nil)
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }
}

struct KeychainError: LocalizedError {
    let status: OSStatus
    var errorDescription: String? {
        "Keychain: \(SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)")"
    }
}
