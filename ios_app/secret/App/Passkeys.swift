import AuthenticationServices
import SwiftUI

extension Data {
    init?(base64URL text: String) {
        var text = text.replacing("-", with: "+").replacing("_", with: "/")
        while text.count % 4 != 0 { text += "=" }
        self.init(base64Encoded: text)
    }
    var base64URL: String {
        base64EncodedString().replacing("+", with: "-").replacing("/", with: "_").replacing("=", with: "")
    }
}

/// Turns the server's WebAuthn options into Apple's passkey requests, and the answers back into JSON.
struct Passkeys {
    let controller: AuthorizationController

    private struct Malformed: LocalizedError {
        var errorDescription: String? { "The server sent passkey options that this app does not understand." }
    }

    private func perform(_ request: ASAuthorizationRequest) async throws -> ASAuthorizationResult {
        do {
            return try await controller.performRequest(request)
        } catch let error as ASAuthorizationError where error.code == .canceled {
            throw CancellationError()
        }
    }

    func create(_ challenge: Challenge) async throws -> JSON {
        guard let options = challenge.options["publicKey"],
              let domain = options["rp"]?["id"]?.string,
              let bytes = options["challenge"]?.string.flatMap(Data.init(base64URL:)),
              let user = options["user"], let name = user["name"]?.string,
              let userID = user["id"]?.string.flatMap(Data.init(base64URL:))
        else { throw Malformed() }

        let request = ASAuthorizationPlatformPublicKeyCredentialProvider(relyingPartyIdentifier: domain)
            .createCredentialRegistrationRequest(challenge: bytes, name: name, userID: userID)
        request.displayName = user["displayName"]?.string
        request.excludedCredentials = (options["excludeCredentials"]?.array ?? [])
            .compactMap { $0["id"]?.string.flatMap(Data.init(base64URL:)) }
            .map { ASAuthorizationPlatformPublicKeyCredentialDescriptor(credentialID: $0) }
        if options["authenticatorSelection"]?["userVerification"]?.string == "required" {
            request.userVerificationPreference = .required
        }

        guard case .passkeyRegistration(let answer) = try await perform(request), let attestation = answer.rawAttestationObject
        else { throw Malformed() }
        let id = JSON.string(answer.credentialID.base64URL)
        return [
            "ceremony_id": .string(challenge.ceremonyId),
            "credential": [
                "id": id, "rawId": id, "type": "public-key",
                "response": [
                    "attestationObject": .string(attestation.base64URL),
                    "clientDataJSON": .string(answer.rawClientDataJSON.base64URL),
                ],
                "clientExtensionResults": [:],
            ],
        ]
    }

    func use(_ challenge: Challenge) async throws -> JSON {
        guard let options = challenge.options["publicKey"],
              let domain = options["rpId"]?.string,
              let bytes = options["challenge"]?.string.flatMap(Data.init(base64URL:))
        else { throw Malformed() }

        let request = ASAuthorizationPlatformPublicKeyCredentialProvider(relyingPartyIdentifier: domain)
            .createCredentialAssertionRequest(challenge: bytes)
        request.allowedCredentials = (options["allowCredentials"]?.array ?? [])
            .compactMap { $0["id"]?.string.flatMap(Data.init(base64URL:)) }
            .map { ASAuthorizationPlatformPublicKeyCredentialDescriptor(credentialID: $0) }
        if options["userVerification"]?.string == "required" { request.userVerificationPreference = .required }

        guard case .passkeyAssertion(let answer) = try await perform(request) else { throw Malformed() }
        let id = JSON.string(answer.credentialID.base64URL)
        return [
            "ceremony_id": .string(challenge.ceremonyId),
            "credential": [
                "id": id, "rawId": id, "type": "public-key",
                "response": [
                    "authenticatorData": .string(answer.rawAuthenticatorData.base64URL),
                    "clientDataJSON": .string(answer.rawClientDataJSON.base64URL),
                    "signature": .string(answer.signature.base64URL),
                    "userHandle": .string(answer.userID.base64URL),
                ],
                "clientExtensionResults": [:],
            ],
        ]
    }
}
