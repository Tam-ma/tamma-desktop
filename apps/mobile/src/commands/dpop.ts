/**
 * RFC 9449 DPoP proof construction for phone → host/relay requests.
 *
 * The private key never leaves the platform keystore: `DpopSigner` is backed
 * by the Secure Enclave / Android Keystore on device (D7-1) and by WebCrypto
 * under test. The builder lives in `@tamma/saqr-protocol/dpop` so the phone,
 * the relay's edge check and the Rust host (`tamma-saqr`) share one format
 * (pinned by cross-language vectors).
 */

export {
  createDpopProof,
  type DpopProofInput,
  type DpopSigner,
  type PublicJwk,
} from "@tamma/saqr-protocol/dpop";
