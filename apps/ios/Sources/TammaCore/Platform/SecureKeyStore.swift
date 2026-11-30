import CryptoKit
import Foundation
#if canImport(Security)
import Security
#endif

/// Persists the device's Saqr key material (Ed25519 DPoP seed + X25519 Noise secret, exported
/// by `SaqrDeviceKeys.exportForKeystore()`), wrapped so it is useless off this device.
public protocol SecureKeyStore: Sendable {
    func save(_ material: Data, label: String) throws
    func load(label: String) throws -> Data?
    func remove(label: String) throws
}

public struct KeyStoreError: Error, Sendable, Equatable {
    public let reason: String
}

/// Test / preview double.
public final class InMemoryKeyStore: SecureKeyStore, @unchecked Sendable {
    private let lock = NSLock()
    private var items: [String: Data] = [:]
    public init() {}
    public func save(_ material: Data, label: String) throws { lock.withLock { items[label] = material } }
    public func load(label: String) throws -> Data? { lock.withLock { items[label] } }
    public func remove(label: String) throws { _ = lock.withLock { items.removeValue(forKey: label) } }
}

/// The Secure Enclave cannot hold Curve25519 keys, so the material is sealed under a
/// Secure Enclave P-256 key agreement: an ephemeral P-256 key agrees with the enclave key,
/// HKDF-SHA256 derives an AES-GCM key, and only `{enclave key blob, ephemeral public key,
/// sealed box}` is stored in the Keychain (`WhenUnlockedThisDeviceOnly`, never synced).
public struct EnclaveWrapper: Sendable {
    public struct Wrapped: Codable, Sendable, Equatable {
        public var enclaveKey: Data
        public var ephemeralPublic: Data
        public var sealed: Data
    }

    static let salt = Data("tamma-ios/keystore/v1".utf8)

    /// Seals with any P-256 agreement private key (the enclave one in production).
    public static func seal(_ material: Data, recipientPublic: P256.KeyAgreement.PublicKey, enclaveKey: Data) throws -> Wrapped {
        let ephemeral = P256.KeyAgreement.PrivateKey()
        let shared = try ephemeral.sharedSecretFromKeyAgreement(with: recipientPublic)
        let wrapping = shared.hkdfDerivedSymmetricKey(using: SHA256.self, salt: salt, sharedInfo: ephemeral.publicKey.rawRepresentation, outputByteCount: 32)
        let box = try AES.GCM.seal(material, using: wrapping)
        guard let combined = box.combined else { throw KeyStoreError(reason: "seal failed") }
        return Wrapped(enclaveKey: enclaveKey, ephemeralPublic: ephemeral.publicKey.rawRepresentation, sealed: combined)
    }

    public static func open(_ wrapped: Wrapped, agree: (P256.KeyAgreement.PublicKey) throws -> SharedSecret) throws -> Data {
        let eph = try P256.KeyAgreement.PublicKey(rawRepresentation: wrapped.ephemeralPublic)
        let wrapping = try agree(eph).hkdfDerivedSymmetricKey(using: SHA256.self, salt: salt, sharedInfo: wrapped.ephemeralPublic, outputByteCount: 32)
        return try AES.GCM.open(AES.GCM.SealedBox(combined: wrapped.sealed), using: wrapping)
    }
}

#if canImport(Security)
/// Production store: Secure Enclave wrapping + Keychain.
public struct SecureEnclaveKeyStore: SecureKeyStore {
    public let service: String
    public init(service: String = "app.tamma.companion.saqr") {
        self.service = service
    }

    public static var isAvailable: Bool { SecureEnclave.isAvailable }

    public func save(_ material: Data, label: String) throws {
        #if targetEnvironment(simulator)
        try keychainWrite(material, label: label)
        #else
        guard SecureEnclave.isAvailable else { throw KeyStoreError(reason: "Secure Enclave unavailable") }
        let enclave = try SecureEnclave.P256.KeyAgreement.PrivateKey()
        let wrapped = try EnclaveWrapper.seal(material, recipientPublic: enclave.publicKey, enclaveKey: enclave.dataRepresentation)
        try keychainWrite(JSONEncoder().encode(wrapped), label: label)
        #endif
    }

    public func load(label: String) throws -> Data? {
        guard let blob = try keychainRead(label: label) else { return nil }
        #if targetEnvironment(simulator)
        return blob
        #else
        let wrapped = try JSONDecoder().decode(EnclaveWrapper.Wrapped.self, from: blob)
        let enclave = try SecureEnclave.P256.KeyAgreement.PrivateKey(dataRepresentation: wrapped.enclaveKey)
        return try EnclaveWrapper.open(wrapped) { try enclave.sharedSecretFromKeyAgreement(with: $0) }
        #endif
    }

    public func remove(label: String) throws {
        let status = SecItemDelete(baseQuery(label) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw KeyStoreError(reason: "keychain delete failed") }
    }

    private func baseQuery(_ label: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: label]
    }

    private func keychainWrite(_ data: Data, label: String) throws {
        let status = SecItemUpdate(baseQuery(label) as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecSuccess { return }
        guard status == errSecItemNotFound else { throw KeyStoreError(reason: "keychain update failed") }
        var q = baseQuery(label)
        q[kSecValueData as String] = data
        q[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        q[kSecAttrSynchronizable as String] = false
        guard SecItemAdd(q as CFDictionary, nil) == errSecSuccess else { throw KeyStoreError(reason: "keychain write failed") }
    }

    private func keychainRead(label: String) throws -> Data? {
        var q = baseQuery(label)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else { throw KeyStoreError(reason: "keychain read failed") }
        return out as? Data
    }
}
#endif
