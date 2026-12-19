//! Native pure-Rust Sigstore SLSA v1 build provenance verification.
//!
//! Verifies GitHub Actions build provenance bundles against the pinned Sigstore
//! Public Good Fulcio CA and Rekor transparency log keys without invoking `gh`
//! or any external verifier binary.

use super::Version;
use super::release::sha256_hex;
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ring::signature::{self, ECDSA_P256_SHA256_ASN1, ED25519, UnparsedPublicKey};
use rustls_pki_types::{CertificateDer, UnixTime};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Write as _, time::Duration};

const REPO_URI: &str = "https://github.com/AksharP5/yt-music-gpui";
const OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
const RUNNER_ENV_GITHUB_HOSTED: &str = "github-hosted";
const DSSE_PAYLOAD_TYPE_INTOTO: &str = "application/vnd.in-toto+json";
const INTOTO_STATEMENT_V1: &str = "https://in-toto.io/Statement/v1";
const SLSA_PROVENANCE_V1: &str = "https://slsa.dev/provenance/v1";

// X.509 OID value bytes (DER without the 0x06 tag and length prefix).
// 1.3.6.1.5.5.7.3.3 (id-kp-codeSigning)
const EKU_CODE_SIGNING: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x03];
// 2.5.29.17 (id-ce-subjectAltName)
const OID_SAN: &[u8] = &[0x55, 0x1d, 0x11];
// 1.3.6.1.4.1.57264.1.1 (Fulcio OIDC Issuer v1, raw UTF-8)
const OID_FULCIO_ISSUER_V1: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x01];
// 1.3.6.1.4.1.57264.1.8 (Fulcio OIDC Issuer v2, DER UTF8String)
const OID_FULCIO_ISSUER_V2: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x08];
// 1.3.6.1.4.1.57264.1.9 (Build Signer URI)
const OID_FULCIO_BUILD_SIGNER_URI: &[u8] =
    &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x09];
// 1.3.6.1.4.1.57264.1.11 (Runner Environment)
const OID_FULCIO_RUNNER_ENV: &[u8] = &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x0b];
// 1.3.6.1.4.1.57264.1.12 (Source Repository URI)
const OID_FULCIO_SOURCE_REPO_URI: &[u8] =
    &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x0c];
// 1.3.6.1.4.1.57264.1.13 (Source Repository Digest)
const OID_FULCIO_SOURCE_REPO_DIGEST: &[u8] =
    &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x0d];
// 1.3.6.1.4.1.57264.1.14 (Source Repository Ref)
const OID_FULCIO_SOURCE_REPO_REF: &[u8] =
    &[0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, 0x0e];

// Official Sigstore Public Good trusted_root.json (`gh attestation trusted-root`,
// line 0, mediaType `application/vnd.dev.sigstore.trustedroot+json;version=0.1`).
//
// Fulcio Root CA: O=sigstore.dev, CN=sigstore (P-384, valid 2021-10-07..2031-10-05)
// SHA-256: 3ba7b6cc4e95469d4d334b49cb257ad8537076fa84b0ca87ff4ecfe6a54680c1 (507 bytes)
const FULCIO_ROOT_CA_DER: &[u8] = &[
    0x30, 0x82, 0x01, 0xf7, 0x30, 0x82, 0x01, 0x7c, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x14, 0x00,
    0xb6, 0x4d, 0x00, 0xf1, 0x5d, 0xc4, 0x73, 0xf0, 0x8d, 0xe0, 0xe5, 0xa0, 0x3c, 0x32, 0x60, 0x28,
    0x40, 0x3b, 0xfe, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03, 0x30,
    0x2a, 0x31, 0x15, 0x30, 0x13, 0x06, 0x03, 0x55, 0x04, 0x0a, 0x13, 0x0c, 0x73, 0x69, 0x67, 0x73,
    0x74, 0x6f, 0x72, 0x65, 0x2e, 0x64, 0x65, 0x76, 0x31, 0x11, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x04,
    0x03, 0x13, 0x08, 0x73, 0x69, 0x67, 0x73, 0x74, 0x6f, 0x72, 0x65, 0x30, 0x1e, 0x17, 0x0d, 0x32,
    0x31, 0x31, 0x30, 0x30, 0x37, 0x31, 0x33, 0x35, 0x36, 0x35, 0x39, 0x5a, 0x17, 0x0d, 0x33, 0x31,
    0x31, 0x30, 0x30, 0x35, 0x31, 0x33, 0x35, 0x36, 0x35, 0x38, 0x5a, 0x30, 0x2a, 0x31, 0x15, 0x30,
    0x13, 0x06, 0x03, 0x55, 0x04, 0x0a, 0x13, 0x0c, 0x73, 0x69, 0x67, 0x73, 0x74, 0x6f, 0x72, 0x65,
    0x2e, 0x64, 0x65, 0x76, 0x31, 0x11, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x04, 0x03, 0x13, 0x08, 0x73,
    0x69, 0x67, 0x73, 0x74, 0x6f, 0x72, 0x65, 0x30, 0x76, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22, 0x03, 0x62, 0x00, 0x04, 0xfb,
    0x5d, 0xe1, 0x53, 0xe2, 0xb6, 0xf7, 0x3d, 0x01, 0xb0, 0x4b, 0x82, 0x1a, 0x8e, 0xd2, 0xe4, 0xdf,
    0xf3, 0xa5, 0x9e, 0x98, 0x1a, 0x9e, 0x06, 0x81, 0x72, 0x56, 0x29, 0xb1, 0x80, 0x6b, 0xe6, 0x2f,
    0xb8, 0xca, 0x70, 0x74, 0xed, 0xc7, 0x9b, 0xdc, 0xb3, 0xf4, 0x38, 0x83, 0x99, 0x77, 0x17, 0xb1,
    0x5f, 0xaf, 0x5c, 0xe6, 0x25, 0x6e, 0xc8, 0x94, 0x50, 0xf8, 0x7c, 0xf4, 0xe7, 0x28, 0xbe, 0x50,
    0x5d, 0xee, 0x05, 0x60, 0x25, 0x1e, 0x98, 0x92, 0xe6, 0xc8, 0x74, 0xf8, 0x7d, 0x86, 0x1c, 0x4e,
    0xd2, 0x5e, 0xb9, 0x35, 0x10, 0x2e, 0x66, 0xd5, 0x3a, 0xf5, 0xf4, 0xbf, 0x60, 0x83, 0xdd, 0xa3,
    0x63, 0x30, 0x61, 0x30, 0x0e, 0x06, 0x03, 0x55, 0x1d, 0x0f, 0x01, 0x01, 0xff, 0x04, 0x04, 0x03,
    0x02, 0x01, 0x06, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff, 0x04, 0x05, 0x30,
    0x03, 0x01, 0x01, 0xff, 0x30, 0x1d, 0x06, 0x03, 0x55, 0x1d, 0x0e, 0x04, 0x16, 0x04, 0x14, 0x58,
    0xc0, 0x1e, 0x5f, 0x91, 0x45, 0xa5, 0x66, 0xa9, 0x7a, 0xcc, 0x90, 0xa1, 0x93, 0x22, 0xd0, 0x2a,
    0xc5, 0xc5, 0xfa, 0x30, 0x1f, 0x06, 0x03, 0x55, 0x1d, 0x23, 0x04, 0x18, 0x30, 0x16, 0x80, 0x14,
    0x58, 0xc0, 0x1e, 0x5f, 0x91, 0x45, 0xa5, 0x66, 0xa9, 0x7a, 0xcc, 0x90, 0xa1, 0x93, 0x22, 0xd0,
    0x2a, 0xc5, 0xc5, 0xfa, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03,
    0x03, 0x69, 0x00, 0x30, 0x66, 0x02, 0x31, 0x00, 0x8f, 0x59, 0xc7, 0x79, 0x76, 0x69, 0xfb, 0x5d,
    0xcd, 0x58, 0x13, 0x5a, 0xf8, 0x40, 0xec, 0x0c, 0xff, 0x06, 0xd5, 0x65, 0xa0, 0xd6, 0xd0, 0x8c,
    0x58, 0xff, 0xd6, 0x1c, 0xfa, 0xa9, 0x69, 0x5a, 0x34, 0x8e, 0x1b, 0x30, 0x78, 0xd1, 0x59, 0x81,
    0x2b, 0x34, 0x78, 0x4e, 0xf0, 0x60, 0x8e, 0x2a, 0x02, 0x31, 0x00, 0xd9, 0x60, 0x7d, 0xa2, 0xdf,
    0x7c, 0xb0, 0x89, 0x28, 0x17, 0x7b, 0xd9, 0x61, 0xd7, 0x77, 0xfd, 0x5b, 0x56, 0x07, 0x96, 0xfd,
    0x4c, 0xd3, 0x1e, 0x6b, 0xb2, 0x31, 0xfe, 0xcb, 0x49, 0xe5, 0x37, 0xdc, 0x2c, 0xb7, 0x80, 0x04,
    0xb1, 0x38, 0x04, 0xd2, 0x4e, 0xb1, 0x0e, 0x2f, 0x9c, 0x11, 0xc9,
];

// Fulcio Intermediate CA: O=sigstore.dev, CN=sigstore-intermediate (P-384, valid 2022-04-13..2031-10-05)
// SHA-256: 15d795348226b4649f750f5802592c393bee7cc53c3b86982175b7ad087efe47 (542 bytes)
const FULCIO_INTERMEDIATE_CA_DER: &[u8] = &[
    0x30, 0x82, 0x02, 0x1a, 0x30, 0x82, 0x01, 0xa1, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x14, 0x00,
    0xb9, 0xd5, 0x89, 0x57, 0xe7, 0x53, 0x46, 0xeb, 0x25, 0xab, 0x26, 0x46, 0x41, 0xeb, 0x9f, 0xf5,
    0x27, 0x7d, 0xa4, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03, 0x30,
    0x2a, 0x31, 0x15, 0x30, 0x13, 0x06, 0x03, 0x55, 0x04, 0x0a, 0x13, 0x0c, 0x73, 0x69, 0x67, 0x73,
    0x74, 0x6f, 0x72, 0x65, 0x2e, 0x64, 0x65, 0x76, 0x31, 0x11, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x04,
    0x03, 0x13, 0x08, 0x73, 0x69, 0x67, 0x73, 0x74, 0x6f, 0x72, 0x65, 0x30, 0x1e, 0x17, 0x0d, 0x32,
    0x32, 0x30, 0x34, 0x31, 0x33, 0x32, 0x30, 0x30, 0x36, 0x31, 0x35, 0x5a, 0x17, 0x0d, 0x33, 0x31,
    0x31, 0x30, 0x30, 0x35, 0x31, 0x33, 0x35, 0x36, 0x35, 0x38, 0x5a, 0x30, 0x37, 0x31, 0x15, 0x30,
    0x13, 0x06, 0x03, 0x55, 0x04, 0x0a, 0x13, 0x0c, 0x73, 0x69, 0x67, 0x73, 0x74, 0x6f, 0x72, 0x65,
    0x2e, 0x64, 0x65, 0x76, 0x31, 0x1e, 0x30, 0x1c, 0x06, 0x03, 0x55, 0x04, 0x03, 0x13, 0x15, 0x73,
    0x69, 0x67, 0x73, 0x74, 0x6f, 0x72, 0x65, 0x2d, 0x69, 0x6e, 0x74, 0x65, 0x72, 0x6d, 0x65, 0x64,
    0x69, 0x61, 0x74, 0x65, 0x30, 0x76, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02,
    0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22, 0x03, 0x62, 0x00, 0x04, 0xf1, 0x15, 0x52, 0xff,
    0x2b, 0x07, 0xf8, 0xd3, 0xaf, 0xb8, 0x36, 0x72, 0x3c, 0x86, 0x6d, 0x8a, 0x58, 0x14, 0x17, 0xd3,
    0x65, 0x6a, 0xb6, 0x29, 0x01, 0xdf, 0x47, 0x3f, 0x5b, 0xc1, 0x04, 0x7d, 0x54, 0xe4, 0x25, 0x7b,
    0xec, 0xb4, 0x92, 0xee, 0xcd, 0x19, 0x88, 0x7e, 0x27, 0x13, 0xb1, 0xef, 0xee, 0x9b, 0x52, 0xe8,
    0xbb, 0xef, 0x47, 0xf4, 0x93, 0x93, 0xbf, 0x7c, 0x2d, 0x58, 0x0c, 0xcc, 0xb9, 0x49, 0xe0, 0x77,
    0x88, 0x7c, 0x5d, 0xed, 0x1d, 0x26, 0x9e, 0xc4, 0xb7, 0x18, 0xa5, 0x20, 0x12, 0xaf, 0x59, 0x12,
    0xd0, 0xdf, 0xd1, 0x80, 0x12, 0x73, 0xff, 0xd8, 0xd6, 0x0a, 0x25, 0xe7, 0xa3, 0x7b, 0x30, 0x79,
    0x30, 0x0e, 0x06, 0x03, 0x55, 0x1d, 0x0f, 0x01, 0x01, 0xff, 0x04, 0x04, 0x03, 0x02, 0x01, 0x06,
    0x30, 0x13, 0x06, 0x03, 0x55, 0x1d, 0x25, 0x04, 0x0c, 0x30, 0x0a, 0x06, 0x08, 0x2b, 0x06, 0x01,
    0x05, 0x05, 0x07, 0x03, 0x03, 0x30, 0x12, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff, 0x04,
    0x08, 0x30, 0x06, 0x01, 0x01, 0xff, 0x02, 0x01, 0x00, 0x30, 0x1d, 0x06, 0x03, 0x55, 0x1d, 0x0e,
    0x04, 0x16, 0x04, 0x14, 0xdf, 0xd3, 0xe9, 0xcf, 0x56, 0x24, 0x11, 0x96, 0xf9, 0xa8, 0xd8, 0xe9,
    0x28, 0x55, 0xa2, 0xc6, 0x2e, 0x18, 0x64, 0x3f, 0x30, 0x1f, 0x06, 0x03, 0x55, 0x1d, 0x23, 0x04,
    0x18, 0x30, 0x16, 0x80, 0x14, 0x58, 0xc0, 0x1e, 0x5f, 0x91, 0x45, 0xa5, 0x66, 0xa9, 0x7a, 0xcc,
    0x90, 0xa1, 0x93, 0x22, 0xd0, 0x2a, 0xc5, 0xc5, 0xfa, 0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x04, 0x03, 0x03, 0x03, 0x67, 0x00, 0x30, 0x64, 0x02, 0x30, 0x3c, 0x2b, 0x10, 0x2b,
    0x80, 0xd8, 0x89, 0x96, 0x03, 0x3c, 0x86, 0x83, 0x8b, 0x91, 0xc5, 0x2a, 0x77, 0xf1, 0x5f, 0x1e,
    0x80, 0x49, 0x25, 0x66, 0x11, 0x17, 0xec, 0xca, 0x76, 0x01, 0x89, 0x7d, 0x97, 0xe9, 0x22, 0x51,
    0x9d, 0x95, 0x3c, 0xe3, 0xff, 0x43, 0x65, 0xd9, 0xc5, 0xbe, 0xfc, 0x66, 0x02, 0x30, 0x4e, 0xb7,
    0xa4, 0x29, 0x06, 0x57, 0x38, 0x27, 0xfd, 0x03, 0xc6, 0xf9, 0x13, 0x0a, 0xaa, 0x5c, 0x96, 0xfc,
    0xe2, 0x2f, 0xa0, 0x42, 0x08, 0xf9, 0xe3, 0x76, 0x52, 0x01, 0xdc, 0xfb, 0xb7, 0x07, 0x1b, 0x0f,
    0x9b, 0x28, 0x14, 0x63, 0xb2, 0x22, 0xdb, 0x36, 0xdd, 0x09, 0xd9, 0x62, 0x8a, 0x8c,
];

// Rekor v1 (https://rekor.sigstore.dev), PKIX_ECDSA_P256_SHA_256, valid from 2021-01-12T11:53:27Z
// SPKI SHA-256 / Key ID: c0d23d6ad406973f9559f3ba2d1ca01f84147d8ffc5b8445c224f98b9591801d
const REKOR_V1_KEY_ID: [u8; 32] = [
    0xc0, 0xd2, 0x3d, 0x6a, 0xd4, 0x06, 0x97, 0x3f, 0x95, 0x59, 0xf3, 0xba, 0x2d, 0x1c, 0xa0, 0x1f,
    0x84, 0x14, 0x7d, 0x8f, 0xfc, 0x5b, 0x84, 0x45, 0xc2, 0x24, 0xf9, 0x8b, 0x95, 0x91, 0x80, 0x1d,
];
const REKOR_V1_PUBKEY_P256: &[u8] = &[
    0x04, 0xd8, 0x6d, 0x98, 0xfb, 0x6b, 0x5a, 0x6d, 0xd4, 0xd5, 0xe4, 0x17, 0x06, 0x88, 0x12, 0x31,
    0xd1, 0xaf, 0x5f, 0x00, 0x5c, 0x2b, 0x90, 0x16, 0xe6, 0x2d, 0x21, 0xad, 0x92, 0xce, 0x0b, 0xde,
    0xa5, 0xfa, 0xc9, 0x86, 0x34, 0xce, 0xe7, 0xc1, 0x9e, 0x10, 0xbc, 0x52, 0xbf, 0xe2, 0xcb, 0x9e,
    0x46, 0x85, 0x63, 0xff, 0xf4, 0x0f, 0xdb, 0x63, 0x62, 0xe1, 0x0b, 0x7d, 0x0c, 0xf7, 0xe4, 0x58,
    0xb7,
];
const REKOR_V1_VALID_START: u64 = 1_610_452_407;

// Rekor v2 (https://log2025-1.rekor.sigstore.dev), PKIX_ED25519, valid from 2025-09-23T00:00:00Z
// SPKI SHA-256: b54813cb63d8859870a5e78500cc6adcfdf59723edae93ee8d25faf2475a0690
// Key ID:       cf1199155bddd051268d1f16ac5c0c75c009f6fb5a63f4177f8e18d7051e3fa0
const REKOR_V2_KEY_ID: [u8; 32] = [
    0xcf, 0x11, 0x99, 0x15, 0x5b, 0xdd, 0xd0, 0x51, 0x26, 0x8d, 0x1f, 0x16, 0xac, 0x5c, 0x0c, 0x75,
    0xc0, 0x09, 0xf6, 0xfb, 0x5a, 0x63, 0xf4, 0x17, 0x7f, 0x8e, 0x18, 0xd7, 0x05, 0x1e, 0x3f, 0xa0,
];
const REKOR_V2_PUBKEY_ED25519: &[u8] = &[
    0xb7, 0xca, 0xe5, 0xa7, 0x59, 0x27, 0x1b, 0x08, 0xdf, 0x6d, 0xc5, 0xc0, 0x60, 0xf6, 0x00, 0x92,
    0x7d, 0x17, 0x88, 0xbc, 0xf5, 0xc7, 0xc3, 0xb8, 0xb7, 0x46, 0x24, 0x12, 0x18, 0x9e, 0xdb, 0x8e,
];
const REKOR_V2_VALID_START: u64 = 1_758_585_600;

#[derive(Clone, Copy)]
enum RekorAlgorithm {
    EcdsaP256Sha256,
    Ed25519,
}

impl RekorAlgorithm {
    fn ring_alg(self) -> &'static dyn signature::VerificationAlgorithm {
        match self {
            Self::EcdsaP256Sha256 => &ECDSA_P256_SHA256_ASN1,
            Self::Ed25519 => &ED25519,
        }
    }
}

struct RekorLogKey<'a> {
    origin: &'a str,
    key_id: [u8; 32],
    algorithm: RekorAlgorithm,
    public_key: &'a [u8],
    valid_start: u64,
    valid_end: Option<u64>,
}

impl RekorLogKey<'_> {
    fn verify(&self, message: &[u8], sig: &[u8]) -> Result<()> {
        UnparsedPublicKey::new(self.algorithm.ring_alg(), self.public_key)
            .verify(message, sig)
            .map_err(|_| anyhow!("Rekor signature verification failed"))
    }
}

struct TrustedRoot<'a> {
    fulcio_roots: &'a [&'a [u8]],
    fulcio_intermediates: &'a [&'a [u8]],
    tlogs: &'a [RekorLogKey<'a>],
}

const SIGSTORE_PUBLIC_GOOD: TrustedRoot<'static> = TrustedRoot {
    fulcio_roots: &[FULCIO_ROOT_CA_DER],
    fulcio_intermediates: &[FULCIO_INTERMEDIATE_CA_DER],
    tlogs: &[
        RekorLogKey {
            origin: "rekor.sigstore.dev",
            key_id: REKOR_V1_KEY_ID,
            algorithm: RekorAlgorithm::EcdsaP256Sha256,
            public_key: REKOR_V1_PUBKEY_P256,
            valid_start: REKOR_V1_VALID_START,
            valid_end: None,
        },
        RekorLogKey {
            origin: "log2025-1.rekor.sigstore.dev",
            key_id: REKOR_V2_KEY_ID,
            algorithm: RekorAlgorithm::Ed25519,
            public_key: REKOR_V2_PUBKEY_ED25519,
            valid_start: REKOR_V2_VALID_START,
            valid_end: None,
        },
    ],
};

pub(super) struct ExpectedProvenance<'a> {
    pub(super) version: Version,
    pub(super) commit_sha: &'a str,
    pub(super) archive_name: &'a str,
    pub(super) archive_sha256: &'a str,
}

/// Verifies at least one SLSA v1 build provenance bundle in `bundle_bytes`
/// against the pinned Sigstore Public Good trust root.
///
/// Accepts either GitHub's attestations API JSON (`{"attestations":[...]}`),
/// newline-delimited Sigstore bundle JSON (JSONL), or a single bundle JSON.
pub(super) fn verify_provenance_bundle(
    bundle_bytes: &[u8],
    expected: &ExpectedProvenance<'_>,
) -> Result<()> {
    verify_provenance_with_root(bundle_bytes, expected, &SIGSTORE_PUBLIC_GOOD)
}

fn verify_provenance_with_root(
    bundle_bytes: &[u8],
    expected: &ExpectedProvenance<'_>,
    root: &TrustedRoot<'_>,
) -> Result<()> {
    let bundles = parse_candidate_bundles(bundle_bytes)?;
    if bundles.is_empty() {
        bail!("No signed build provenance attestations were published for this release archive");
    }

    let mut slsa_seen = false;
    let mut last_error: Option<anyhow::Error> = None;

    for bundle in &bundles {
        let Some(envelope) = &bundle.dsse_envelope else {
            continue;
        };
        if envelope.payload_type != DSSE_PAYLOAD_TYPE_INTOTO {
            continue;
        }
        let Ok(payload_bytes) = BASE64.decode(&envelope.payload) else {
            continue;
        };
        let Ok(statement) = serde_json::from_slice::<InTotoStatement>(&payload_bytes) else {
            continue;
        };
        if statement.statement_type != INTOTO_STATEMENT_V1
            || statement.predicate_type != SLSA_PROVENANCE_V1
        {
            continue;
        }

        slsa_seen = true;
        match verify_slsa_bundle(bundle, envelope, &payload_bytes, &statement, expected, root) {
            Ok(()) => return Ok(()),
            Err(error) => last_error = Some(error),
        }
    }

    if let Some(error) = last_error {
        return Err(error.context("Build provenance verification failed"));
    }
    if !slsa_seen {
        bail!("No SLSA v1 build provenance attestation was published for this release archive");
    }
    bail!("Build provenance verification failed")
}

fn parse_candidate_bundles(bytes: &[u8]) -> Result<Vec<SigstoreBundle>> {
    if let Ok(api) = serde_json::from_slice::<AttestationsApiResponse>(bytes) {
        return Ok(api
            .attestations
            .into_iter()
            .filter_map(|record| serde_json::from_value::<SigstoreBundle>(record.bundle).ok())
            .collect());
    }
    if let Ok(single) = serde_json::from_slice::<SigstoreBundle>(bytes)
        && single.dsse_envelope.is_some()
    {
        return Ok(vec![single]);
    }

    let text = std::str::from_utf8(bytes).context("Attestation bundle is not valid UTF-8")?;
    let mut bundles = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bundle: SigstoreBundle =
            serde_json::from_str(trimmed).context("Invalid Sigstore bundle JSON")?;
        bundles.push(bundle);
    }
    Ok(bundles)
}

fn verify_slsa_bundle(
    bundle: &SigstoreBundle,
    envelope: &DsseEnvelope,
    payload_bytes: &[u8],
    statement: &InTotoStatement,
    expected: &ExpectedProvenance<'_>,
    root: &TrustedRoot<'_>,
) -> Result<()> {
    // 1. Check the in-toto SLSA v1 statement binds the exact archive name and SHA-256 digest.
    let subject_matches = statement.subject.iter().any(|subject| {
        subject.name.as_deref() == Some(expected.archive_name)
            && subject.digest.sha256.as_deref() == Some(expected.archive_sha256)
    });
    if !subject_matches {
        bail!("SLSA provenance statement does not match the release archive name and SHA-256");
    }

    // 2. Decode the DSSE signature and leaf certificate.
    let sig_entry = match envelope.signatures.as_slice() {
        [only] => only,
        [] => bail!("DSSE envelope has no signature"),
        _ => bail!("DSSE envelope must contain exactly one signature"),
    };
    let dsse_sig = BASE64
        .decode(&sig_entry.sig)
        .context("Invalid base64 in DSSE signature")?;
    let leaf_der = extract_leaf_certificate(&bundle.verification_material)?;

    // 3. Require a valid Rekor transparency log entry binding the leaf cert, DSSE signature,
    //    and DSSE payload hash, and obtain the authenticated integratedTime.
    let integrated_time = verify_tlog_entries(
        &bundle.verification_material.tlog_entries,
        &leaf_der,
        &dsse_sig,
        payload_bytes,
        root,
    )?;

    // 4. Verify the X.509 certificate chain to a pinned Fulcio Root CA at integratedTime
    //    with required codeSigning EKU.
    let leaf_cert_der = CertificateDer::from(leaf_der.as_slice());
    let end_entity = webpki::EndEntityCert::try_from(&leaf_cert_der)
        .map_err(|error| anyhow!("Could not parse signing certificate: {error:?}"))?;

    let mut anchors = Vec::with_capacity(root.fulcio_roots.len());
    for &root_der in root.fulcio_roots {
        let cert_der = CertificateDer::from(root_der);
        let anchor = webpki::anchor_from_trusted_cert(&cert_der)
            .map_err(|error| anyhow!("Pinned Fulcio root certificate is invalid: {error:?}"))?;
        anchors.push(anchor.to_owned());
    }
    let intermediates: Vec<CertificateDer<'_>> = root
        .fulcio_intermediates
        .iter()
        .map(|&der| CertificateDer::from(der))
        .collect();

    end_entity
        .verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &anchors,
            &intermediates,
            UnixTime::since_unix_epoch(Duration::from_secs(integrated_time)),
            webpki::KeyUsage::required(EKU_CODE_SIGNING),
            None,
            None,
        )
        .map_err(|error| anyhow!("Fulcio certificate chain verification failed: {error:?}"))?;

    // 5. Verify the DSSEv1 Pre-Authentication Encoding signature with the verified leaf key.
    let pae = dsse_pae(&envelope.payload_type, payload_bytes);
    verify_dsse_signature(&end_entity, &pae, &dsse_sig)?;

    // 6. Enforce all Fulcio GitHub Actions OIDC identity extensions on the verified leaf cert.
    verify_fulcio_extensions(&leaf_der, expected)?;

    Ok(())
}

fn extract_leaf_certificate(vm: &VerificationMaterial) -> Result<Vec<u8>> {
    if let Some(cert) = &vm.certificate {
        return BASE64
            .decode(&cert.raw_bytes)
            .context("Invalid base64 in leaf certificate");
    }
    if let Some(chain) = &vm.x509_certificate_chain
        && let Some(first) = chain.certificates.first()
    {
        return BASE64
            .decode(&first.raw_bytes)
            .context("Invalid base64 in certificate chain leaf");
    }
    bail!("Sigstore bundle is missing a signing certificate")
}

fn dsse_pae(payload_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut pae = Vec::with_capacity(32 + payload_type.len() + payload.len());
    let _ = write!(
        &mut pae,
        "DSSEv1 {} {} {} ",
        payload_type.len(),
        payload_type,
        payload.len()
    );
    pae.extend_from_slice(payload);
    pae
}

fn verify_dsse_signature(
    end_entity: &webpki::EndEntityCert<'_>,
    pae: &[u8],
    sig: &[u8],
) -> Result<()> {
    let algs = [
        webpki::ring::ECDSA_P256_SHA256,
        webpki::ring::ECDSA_P384_SHA384,
        webpki::ring::ED25519,
    ];
    for alg in algs {
        match end_entity.verify_signature(alg, pae, sig) {
            Ok(()) => return Ok(()),
            Err(webpki::Error::UnsupportedSignatureAlgorithmForPublicKeyContext(_)) => continue,
            Err(error) => bail!("DSSE signature verification failed: {error:?}"),
        }
    }
    bail!("Signing certificate uses an unsupported public key algorithm")
}

fn verify_tlog_entries(
    entries: &[TlogEntry],
    leaf_der: &[u8],
    dsse_sig: &[u8],
    payload_bytes: &[u8],
    root: &TrustedRoot<'_>,
) -> Result<u64> {
    if entries.is_empty() {
        bail!("Sigstore bundle is missing Rekor transparency log entries");
    }
    let payload_sha256 = sha256_hex(payload_bytes);
    let mut last_error: Option<anyhow::Error> = None;

    for entry in entries {
        match verify_single_tlog_entry(entry, leaf_der, dsse_sig, &payload_sha256, root) {
            Ok(integrated_time) => return Ok(integrated_time),
            Err(error) => last_error = Some(error),
        }
    }

    Err(last_error.unwrap_or_else(|| anyhow!("No valid Rekor transparency log entry found")))
}

fn verify_single_tlog_entry(
    entry: &TlogEntry,
    leaf_der: &[u8],
    dsse_sig: &[u8],
    payload_sha256: &str,
    root: &TrustedRoot<'_>,
) -> Result<u64> {
    let key_id_bytes = BASE64
        .decode(&entry.log_id.key_id)
        .context("Invalid base64 in Rekor logId")?;
    let key_id: [u8; 32] = key_id_bytes
        .try_into()
        .map_err(|_| anyhow!("Rekor logId is not 32 bytes"))?;
    let Some(rekor_key) = root.tlogs.iter().find(|k| k.key_id == key_id) else {
        bail!("Rekor transparency log key is not in the pinned trust root");
    };

    let integrated_time = entry
        .integrated_time
        .as_ref()
        .ok_or_else(|| anyhow!("Rekor entry is missing integratedTime"))?
        .as_u64()
        .context("Invalid Rekor integratedTime")?;
    if integrated_time == 0 {
        bail!("Rekor integratedTime must be positive");
    }
    if integrated_time < rekor_key.valid_start
        || rekor_key.valid_end.is_some_and(|end| integrated_time > end)
    {
        bail!("Rekor integratedTime is outside the pinned log key validity window");
    }

    if !is_strict_base64(&entry.canonicalized_body) {
        bail!("Rekor canonicalizedBody contains invalid base64 characters");
    }
    let body_bytes = BASE64
        .decode(&entry.canonicalized_body)
        .context("Invalid base64 in Rekor canonicalizedBody")?;

    // Require a verified Signed Entry Timestamp (SET) to cryptographically bind
    // `integratedTime` to the pinned Rekor log key before trusting it as the
    // leaf certificate verification timestamp.
    let promise = entry
        .inclusion_promise
        .as_ref()
        .ok_or_else(|| anyhow!("Rekor entry is missing a Signed Entry Timestamp"))?;
    let log_index = entry
        .log_index
        .as_ref()
        .context("Rekor inclusionPromise is missing logIndex")?
        .as_i64()
        .context("Invalid Rekor logIndex")?;
    if log_index < 0 {
        bail!("Rekor logIndex cannot be negative");
    }
    let set_sig = BASE64
        .decode(&promise.signed_entry_timestamp)
        .context("Invalid base64 in Rekor signedEntryTimestamp")?;
    let log_id_hex = encode_hex(&key_id);
    // RFC 8785 canonical JSON of the Rekor SET payload.
    let set_payload = format!(
        "{{\"body\":\"{}\",\"integratedTime\":{integrated_time},\"logID\":\"{log_id_hex}\",\"logIndex\":{log_index}}}",
        entry.canonicalized_body
    );
    rekor_key
        .verify(set_payload.as_bytes(), &set_sig)
        .context("Rekor Signed Entry Timestamp (SET) verification failed")?;

    // Whenever an inclusion proof is present, verify both the Merkle proof and
    // its signed checkpoint (never silently skip a missing checkpoint).
    if let Some(proof) = &entry.inclusion_proof {
        verify_merkle_inclusion_proof(proof, &body_bytes)?;
        let checkpoint = proof
            .checkpoint
            .as_ref()
            .ok_or_else(|| anyhow!("Rekor inclusion proof is missing a signed checkpoint"))?;
        verify_checkpoint(&checkpoint.envelope, proof, rekor_key)?;
    }

    verify_canonicalized_body(&body_bytes, leaf_der, dsse_sig, payload_sha256)?;
    Ok(integrated_time)
}

fn is_strict_base64(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn verify_merkle_inclusion_proof(proof: &InclusionProof, leaf_data: &[u8]) -> Result<()> {
    let index = proof
        .log_index
        .as_u64()
        .context("Invalid inclusionProof.logIndex")?;
    let tree_size = proof
        .tree_size
        .as_u64()
        .context("Invalid inclusionProof.treeSize")?;
    if tree_size == 0 || index >= tree_size {
        bail!("Invalid Merkle inclusion proof index or tree size");
    }

    let expected_root: [u8; 32] = BASE64
        .decode(&proof.root_hash)
        .context("Invalid base64 in inclusionProof.rootHash")?
        .try_into()
        .map_err(|_| anyhow!("inclusionProof.rootHash is not 32 bytes"))?;

    let mut leaf_hasher = Sha256::new();
    leaf_hasher.update([0x00]);
    leaf_hasher.update(leaf_data);
    let mut hash: [u8; 32] = leaf_hasher.finalize().into();

    let mut fn_idx = index;
    let mut sn_idx = tree_size - 1;

    for sibling_b64 in &proof.hashes {
        if sn_idx == 0 {
            bail!("Merkle inclusion proof has trailing hashes");
        }
        let sibling: [u8; 32] = BASE64
            .decode(sibling_b64)
            .context("Invalid base64 in Merkle proof hash")?
            .try_into()
            .map_err(|_| anyhow!("Merkle proof hash is not 32 bytes"))?;

        let mut node_hasher = Sha256::new();
        node_hasher.update([0x01]);
        if (fn_idx & 1) == 1 || fn_idx == sn_idx {
            node_hasher.update(sibling);
            node_hasher.update(hash);
            while (fn_idx & 1) == 0 && fn_idx != 0 {
                fn_idx >>= 1;
                sn_idx >>= 1;
            }
        } else {
            node_hasher.update(hash);
            node_hasher.update(sibling);
        }
        hash = node_hasher.finalize().into();
        fn_idx >>= 1;
        sn_idx >>= 1;
    }

    if sn_idx != 0 || hash != expected_root {
        bail!("Rekor Merkle inclusion proof did not match rootHash");
    }
    Ok(())
}

fn verify_checkpoint(
    envelope: &str,
    proof: &InclusionProof,
    rekor_key: &RekorLogKey<'_>,
) -> Result<()> {
    if envelope.contains('\r') {
        bail!("Malformed Rekor checkpoint note: unexpected carriage return");
    }
    let (body, sigs_section) = envelope
        .split_once("\n\n")
        .ok_or_else(|| anyhow!("Malformed Rekor checkpoint note"))?;
    let mut lines = body.split('\n');
    let origin = lines
        .next()
        .ok_or_else(|| anyhow!("Rekor checkpoint missing origin"))?;
    let size_line = lines
        .next()
        .ok_or_else(|| anyhow!("Rekor checkpoint missing tree size"))?;
    let root_line = lines
        .next()
        .ok_or_else(|| anyhow!("Rekor checkpoint missing root hash"))?;
    if lines.any(str::is_empty) {
        bail!("Malformed Rekor checkpoint note body");
    }

    let origin_matches = origin == rekor_key.origin
        || origin
            .strip_prefix(rekor_key.origin)
            .and_then(|rest| rest.strip_prefix(" - "))
            .is_some_and(|shard| !shard.is_empty() && shard.bytes().all(|b| b.is_ascii_digit()));
    if !origin_matches {
        bail!("Rekor checkpoint origin does not match pinned log");
    }

    if size_line.is_empty() || !size_line.bytes().all(|b| b.is_ascii_digit()) {
        bail!("Invalid tree size in Rekor checkpoint");
    }
    let checkpoint_size: u64 = size_line
        .parse()
        .context("Invalid tree size in Rekor checkpoint")?;
    let proof_size = proof
        .tree_size
        .as_u64()
        .context("Invalid inclusionProof.treeSize")?;
    if checkpoint_size != proof_size {
        bail!("Rekor checkpoint tree size does not match inclusion proof");
    }

    let checkpoint_root = BASE64
        .decode(root_line)
        .context("Invalid base64 root hash in Rekor checkpoint")?;
    let proof_root = BASE64
        .decode(&proof.root_hash)
        .context("Invalid base64 rootHash in inclusion proof")?;
    if checkpoint_root.len() != 32 || checkpoint_root != proof_root {
        bail!("Rekor checkpoint root hash does not match inclusion proof");
    }

    let sigs_trimmed = sigs_section
        .strip_suffix('\n')
        .ok_or_else(|| anyhow!("Rekor checkpoint signatures missing trailing newline"))?;
    if sigs_trimmed.is_empty() {
        bail!("Rekor checkpoint has no signatures");
    }

    let signed_payload = format!("{body}\n");
    let expected_hint = &rekor_key.key_id[..4];
    let mut verified = false;

    for line in sigs_trimmed.split('\n') {
        let rest = line
            .strip_prefix("\u{2014} ")
            .ok_or_else(|| anyhow!("Malformed signature line in Rekor checkpoint"))?;
        let (signer_name, sig_b64) = rest
            .split_once(' ')
            .ok_or_else(|| anyhow!("Malformed signature line in Rekor checkpoint"))?;
        if signer_name.is_empty() || sig_b64.contains(' ') || !is_strict_base64(sig_b64) {
            bail!("Malformed signature encoding in Rekor checkpoint");
        }
        if signer_name != rekor_key.origin {
            continue;
        }
        let raw_sig = BASE64
            .decode(sig_b64)
            .context("Invalid base64 in Rekor checkpoint signature")?;
        let (Some(hint), Some(sig_bytes)) = (raw_sig.get(..4), raw_sig.get(4..)) else {
            bail!("Truncated Rekor checkpoint signature");
        };
        if hint != expected_hint {
            continue;
        }
        rekor_key
            .verify(signed_payload.as_bytes(), sig_bytes)
            .context("Rekor checkpoint signature verification failed")?;
        verified = true;
    }

    if !verified {
        bail!("Rekor checkpoint signature verification failed");
    }
    Ok(())
}

fn verify_canonicalized_body(
    body_bytes: &[u8],
    leaf_der: &[u8],
    dsse_sig: &[u8],
    payload_sha256: &str,
) -> Result<()> {
    let body: RekorBody =
        serde_json::from_slice(body_bytes).context("Invalid Rekor canonicalizedBody JSON")?;

    match body.kind.as_str() {
        "dsse" => {
            let spec: RekorDsseSpec =
                serde_json::from_value(body.spec).context("Invalid Rekor dsse entry spec")?;
            if spec.payload_hash.algorithm != "sha256" || spec.payload_hash.value != payload_sha256
            {
                bail!("Rekor dsse entry payloadHash does not match DSSE payload");
            }
            let bound = spec.signatures.iter().any(|entry| {
                let sig_ok = BASE64
                    .decode(&entry.signature)
                    .is_ok_and(|decoded| decoded == dsse_sig);
                let cert_ok = decode_b64_pem_certificate(&entry.verifier)
                    .is_ok_and(|decoded| decoded == leaf_der);
                sig_ok && cert_ok
            });
            if !bound {
                bail!("Rekor dsse entry does not bind the signing certificate and DSSE signature");
            }
            Ok(())
        }
        "intoto" => {
            let spec: RekorIntotoSpec =
                serde_json::from_value(body.spec).context("Invalid Rekor intoto entry spec")?;
            let hash_matches = spec
                .content
                .payload_hash
                .as_ref()
                .is_some_and(|h| h.algorithm == "sha256" && h.value == payload_sha256);
            if !hash_matches {
                bail!("Rekor intoto entry payloadHash does not match DSSE payload");
            }
            let bound = spec.content.envelope.signatures.iter().any(|entry| {
                let sig_ok = decode_intoto_sig(&entry.sig).is_ok_and(|s| s == dsse_sig);
                let cert_ok = decode_b64_pem_certificate(&entry.public_key)
                    .is_ok_and(|decoded| decoded == leaf_der);
                sig_ok && cert_ok
            });
            if !bound {
                bail!(
                    "Rekor intoto entry does not bind the signing certificate and DSSE signature"
                );
            }
            Ok(())
        }
        other => bail!("Unsupported Rekor entry kind: {other}"),
    }
}

fn decode_intoto_sig(value: &str) -> Result<Vec<u8>> {
    let first = BASE64
        .decode(value)
        .context("Invalid base64 in Rekor intoto signature")?;
    if let Ok(text) = std::str::from_utf8(&first)
        && let Ok(second) = BASE64.decode(text.trim())
    {
        return Ok(second);
    }
    Ok(first)
}

fn decode_b64_pem_certificate(b64_pem: &str) -> Result<Vec<u8>> {
    let pem_bytes = BASE64
        .decode(b64_pem)
        .context("Invalid base64 in Rekor certificate verifier")?;
    let pem = std::str::from_utf8(&pem_bytes).context("Rekor verifier PEM is not UTF-8")?;
    let trimmed = pem.trim();
    let without_begin = trimmed
        .strip_prefix("-----BEGIN CERTIFICATE-----")
        .ok_or_else(|| anyhow!("Rekor verifier is not a PEM certificate"))?;
    let inner = without_begin
        .strip_suffix("-----END CERTIFICATE-----")
        .ok_or_else(|| anyhow!("Rekor verifier PEM is missing END marker"))?;
    if inner.contains("-----BEGIN ") || inner.contains("-----END ") {
        bail!("Rekor verifier PEM contains multiple blocks");
    }
    let clean: String = inner
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    BASE64
        .decode(clean)
        .context("Invalid base64 inside Rekor verifier PEM")
}

// ============================================================================
// Strict, bounds-checked, zero-unsafe ASN.1 DER parser for X.509 v3 extensions
// ============================================================================

struct DerReader<'a> {
    bytes: &'a [u8],
}

impl<'a> DerReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn peek_tag(&self) -> Option<u8> {
        self.bytes.first().copied()
    }

    fn read_byte(&mut self) -> Result<u8> {
        let (&first, rest) = self
            .bytes
            .split_first()
            .ok_or_else(|| anyhow!("Truncated DER input"))?;
        self.bytes = rest;
        Ok(first)
    }

    fn read_length(&mut self) -> Result<usize> {
        let first = self.read_byte()?;
        if (first & 0x80) == 0 {
            return Ok(usize::from(first));
        }
        let num_octets = usize::from(first & 0x7f);
        if num_octets == 0 || num_octets > 4 {
            bail!("Invalid DER length encoding");
        }
        let mut len: usize = 0;
        for index in 0..num_octets {
            let octet = self.read_byte()?;
            if index == 0 && octet == 0 {
                bail!("Non-minimal DER length encoding");
            }
            len = (len << 8) | usize::from(octet);
        }
        if len < 0x80 {
            bail!("Non-minimal DER long-form length");
        }
        Ok(len)
    }

    fn read_tlv(&mut self) -> Result<(u8, &'a [u8])> {
        let tag = self.read_byte()?;
        let len = self.read_length()?;
        if self.bytes.len() < len {
            bail!("DER element extends past end of buffer");
        }
        let (value, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok((tag, value))
    }

    fn expect_tag(&mut self, expected_tag: u8) -> Result<&'a [u8]> {
        let (tag, value) = self.read_tlv()?;
        if tag != expected_tag {
            bail!("Unexpected DER tag: expected 0x{expected_tag:02x}, got 0x{tag:02x}");
        }
        Ok(value)
    }

    fn ensure_empty(&self) -> Result<()> {
        if !self.is_empty() {
            bail!("Trailing bytes after DER structure");
        }
        Ok(())
    }
}

fn parse_x509_extensions(cert_der: &[u8]) -> Result<BTreeMap<&[u8], &[u8]>> {
    let mut outer = DerReader::new(cert_der);
    let cert_seq = outer.expect_tag(0x30)?;
    outer.ensure_empty()?;

    let mut cert = DerReader::new(cert_seq);
    let tbs_bytes = cert.expect_tag(0x30)?;
    let _sig_alg = cert.expect_tag(0x30)?;
    let _sig_val = cert.expect_tag(0x03)?;
    cert.ensure_empty()?;

    let mut tbs = DerReader::new(tbs_bytes);
    // Version [0] EXPLICIT INTEGER (must be v3 = 2 for extensions)
    let version_wrap = tbs.expect_tag(0xa0)?;
    let mut version_reader = DerReader::new(version_wrap);
    let version_int = version_reader.expect_tag(0x02)?;
    version_reader.ensure_empty()?;
    if version_int != [0x02] {
        bail!("Signing certificate must be X.509 v3");
    }

    let _serial = tbs.expect_tag(0x02)?;
    let _signature = tbs.expect_tag(0x30)?;
    let _issuer = tbs.expect_tag(0x30)?;
    let _validity = tbs.expect_tag(0x30)?;
    let _subject = tbs.expect_tag(0x30)?;
    let _spki = tbs.expect_tag(0x30)?;

    // Optional issuerUniqueID [1] and subjectUniqueID [2]
    if tbs.peek_tag() == Some(0x81) {
        let _ = tbs.expect_tag(0x81)?;
    }
    if tbs.peek_tag() == Some(0x82) {
        let _ = tbs.expect_tag(0x82)?;
    }

    let ext_wrapper = tbs.expect_tag(0xa3)?;
    tbs.ensure_empty()?;

    let mut ext_wrap_reader = DerReader::new(ext_wrapper);
    let ext_seq_bytes = ext_wrap_reader.expect_tag(0x30)?;
    ext_wrap_reader.ensure_empty()?;

    let mut ext_seq = DerReader::new(ext_seq_bytes);
    let mut extensions = BTreeMap::new();
    while !ext_seq.is_empty() {
        let entry_bytes = ext_seq.expect_tag(0x30)?;
        let mut entry = DerReader::new(entry_bytes);
        let oid = entry.expect_tag(0x06)?;
        if entry.peek_tag() == Some(0x01) {
            let critical = entry.expect_tag(0x01)?;
            if critical.len() != 1 || !matches!(critical[0], 0x00 | 0xff) {
                bail!("Invalid DER BOOLEAN in X.509 extension");
            }
        }
        let value = entry.expect_tag(0x04)?;
        entry.ensure_empty()?;
        if extensions.insert(oid, value).is_some() {
            bail!("Signing certificate contains a duplicate X.509 extension OID");
        }
    }
    Ok(extensions)
}

fn parse_san_uris(san_ext_value: &[u8]) -> Result<Vec<&str>> {
    let mut outer = DerReader::new(san_ext_value);
    let seq_bytes = outer.expect_tag(0x30)?;
    outer.ensure_empty()?;

    let mut seq = DerReader::new(seq_bytes);
    let mut uris = Vec::new();
    while !seq.is_empty() {
        let (tag, value) = seq.read_tlv()?;
        if tag == 0x86 {
            let uri = std::str::from_utf8(value).context("SAN URI extension is not valid UTF-8")?;
            uris.push(uri);
        }
    }
    Ok(uris)
}

fn parse_der_utf8_string(ext_value: &[u8]) -> Result<&str> {
    let mut reader = DerReader::new(ext_value);
    let raw = reader.expect_tag(0x0c)?;
    reader.ensure_empty()?;
    std::str::from_utf8(raw).context("Fulcio UTF8String extension is not valid UTF-8")
}

fn verify_fulcio_extensions(leaf_der: &[u8], expected: &ExpectedProvenance<'_>) -> Result<()> {
    let extensions = parse_x509_extensions(leaf_der)?;
    let expected_ref = format!("refs/tags/v{}", expected.version);
    let expected_signer_uri = format!("{REPO_URI}/.github/workflows/release.yml@{expected_ref}");

    // 1. Subject Alternative Name URI
    let san_value = extensions
        .get(OID_SAN)
        .ok_or_else(|| anyhow!("Signing certificate is missing Subject Alternative Name"))?;
    let san_uris = parse_san_uris(san_value)?;
    if san_uris.as_slice() != [expected_signer_uri.as_str()] {
        bail!("Signing certificate SAN URI does not match release workflow and tag");
    }

    // 2. Fulcio OIDC Issuer (v2 DER UTF8String, fallback to v1 raw UTF-8; both must match if present)
    let issuer_v2 = extensions
        .get(OID_FULCIO_ISSUER_V2)
        .map(|raw| parse_der_utf8_string(raw))
        .transpose()?;
    let issuer_v1 = extensions
        .get(OID_FULCIO_ISSUER_V1)
        .map(|raw| std::str::from_utf8(raw).context("Fulcio Issuer v1 extension is not UTF-8"))
        .transpose()?;
    match (issuer_v2, issuer_v1) {
        (Some(v2), Some(v1)) => {
            if v2 != OIDC_ISSUER || v1 != OIDC_ISSUER {
                bail!("Signing certificate OIDC issuer does not match GitHub Actions");
            }
        }
        (Some(v2), None) => {
            if v2 != OIDC_ISSUER {
                bail!("Signing certificate OIDC issuer does not match GitHub Actions");
            }
        }
        (None, Some(v1)) => {
            if v1 != OIDC_ISSUER {
                bail!("Signing certificate OIDC issuer does not match GitHub Actions");
            }
        }
        (None, None) => bail!("Signing certificate is missing Fulcio OIDC issuer extension"),
    }

    // 3. Required Fulcio v2 GitHub Actions provenance extensions
    let required_checks: [(&[u8], &str, &str); 5] = [
        (
            OID_FULCIO_BUILD_SIGNER_URI,
            expected_signer_uri.as_str(),
            "build signer URI",
        ),
        (
            OID_FULCIO_RUNNER_ENV,
            RUNNER_ENV_GITHUB_HOSTED,
            "runner environment",
        ),
        (
            OID_FULCIO_SOURCE_REPO_URI,
            REPO_URI,
            "source repository URI",
        ),
        (
            OID_FULCIO_SOURCE_REPO_DIGEST,
            expected.commit_sha,
            "source repository digest",
        ),
        (
            OID_FULCIO_SOURCE_REPO_REF,
            expected_ref.as_str(),
            "source repository ref",
        ),
    ];

    for (oid, expected_value, label) in required_checks {
        let raw = extensions
            .get(oid)
            .ok_or_else(|| anyhow!("Signing certificate is missing Fulcio {label} extension"))?;
        let actual = parse_der_utf8_string(raw)?;
        if actual != expected_value {
            bail!("Signing certificate Fulcio {label} does not match expected release");
        }
    }

    Ok(())
}

// ============================================================================
// Serde models for Sigstore Bundle v0.3, GitHub Attestations API, Rekor, DSSE
// ============================================================================

#[derive(Deserialize)]
struct AttestationsApiResponse {
    attestations: Vec<AttestationRecord>,
}

#[derive(Deserialize)]
struct AttestationRecord {
    #[serde(default)]
    bundle: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SigstoreBundle {
    verification_material: VerificationMaterial,
    dsse_envelope: Option<DsseEnvelope>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerificationMaterial {
    certificate: Option<X509Certificate>,
    x509_certificate_chain: Option<X509CertificateChain>,
    #[serde(default)]
    tlog_entries: Vec<TlogEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct X509CertificateChain {
    certificates: Vec<X509Certificate>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct X509Certificate {
    raw_bytes: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TlogEntry {
    log_index: Option<JsonInt>,
    log_id: LogId,
    integrated_time: Option<JsonInt>,
    inclusion_promise: Option<InclusionPromise>,
    inclusion_proof: Option<InclusionProof>,
    canonicalized_body: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LogId {
    key_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InclusionPromise {
    signed_entry_timestamp: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InclusionProof {
    log_index: JsonInt,
    root_hash: String,
    tree_size: JsonInt,
    #[serde(default)]
    hashes: Vec<String>,
    checkpoint: Option<Checkpoint>,
}

#[derive(Deserialize)]
struct Checkpoint {
    envelope: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum JsonInt {
    String(String),
    Signed(i64),
    Unsigned(u64),
}

impl JsonInt {
    fn as_u64(&self) -> Result<u64> {
        match self {
            Self::String(s) => s.parse::<u64>().context("Invalid unsigned integer string"),
            Self::Signed(v) => u64::try_from(*v).context("Integer cannot be negative"),
            Self::Unsigned(v) => Ok(*v),
        }
    }

    fn as_i64(&self) -> Result<i64> {
        match self {
            Self::String(s) => s.parse::<i64>().context("Invalid signed integer string"),
            Self::Signed(v) => Ok(*v),
            Self::Unsigned(v) => i64::try_from(*v).context("Integer out of i64 range"),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DsseEnvelope {
    payload: String,
    payload_type: String,
    signatures: Vec<DsseSignature>,
}

#[derive(Deserialize)]
struct DsseSignature {
    sig: String,
}

#[derive(Deserialize)]
struct InTotoStatement {
    #[serde(rename = "_type")]
    statement_type: String,
    #[serde(rename = "predicateType")]
    predicate_type: String,
    #[serde(default)]
    subject: Vec<InTotoSubject>,
}

#[derive(Deserialize)]
struct InTotoSubject {
    name: Option<String>,
    #[serde(default)]
    digest: InTotoDigest,
}

#[derive(Default, Deserialize)]
struct InTotoDigest {
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct RekorBody {
    kind: String,
    spec: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RekorDsseSpec {
    payload_hash: RekorHash,
    #[serde(default)]
    signatures: Vec<RekorDsseSignature>,
}

#[derive(Deserialize)]
struct RekorDsseSignature {
    signature: String,
    verifier: String,
}

#[derive(Deserialize)]
struct RekorIntotoSpec {
    content: RekorIntotoContent,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RekorIntotoContent {
    payload_hash: Option<RekorHash>,
    envelope: RekorIntotoEnvelope,
}

#[derive(Deserialize)]
struct RekorIntotoEnvelope {
    #[serde(default)]
    signatures: Vec<RekorIntotoSignature>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RekorIntotoSignature {
    sig: String,
    public_key: String,
}

#[derive(Deserialize)]
struct RekorHash {
    algorithm: String,
    value: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair},
    };

    // Minimal DER encoders strictly for building synthetic test certificates in unit tests.
    fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = content.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len <= 0xff {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xff) as u8);
        }
        out.extend_from_slice(content);
        out
    }

    fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for part in parts {
            body.extend_from_slice(part);
        }
        der_tlv(0x30, &body)
    }

    fn der_oid(value: &[u8]) -> Vec<u8> {
        der_tlv(0x06, value)
    }

    fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
        let mut body = Vec::with_capacity(bytes.len() + 1);
        body.push(0x00);
        body.extend_from_slice(bytes);
        der_tlv(0x03, &body)
    }

    fn der_utf8(s: &str) -> Vec<u8> {
        der_tlv(0x0c, s.as_bytes())
    }

    fn der_cn(cn: &str) -> Vec<u8> {
        // RDN SEQUENCE { SET { SEQUENCE { OID 2.5.4.3, UTF8String cn } } }
        let atv = der_seq(&[der_oid(&[0x55, 0x04, 0x03]), der_utf8(cn)]);
        let rdn = der_tlv(0x31, &atv);
        der_seq(&[rdn])
    }

    fn der_spki_p256(pubkey_uncompressed: &[u8]) -> Vec<u8> {
        // id-ecPublicKey (1.2.840.10045.2.1) + prime256v1 (1.2.840.10045.3.1.7)
        let alg = der_seq(&[
            der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
            der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]),
        ]);
        der_seq(&[alg, der_bit_string(pubkey_uncompressed)])
    }

    fn der_sig_alg_ecdsa_sha256() -> Vec<u8> {
        // ecdsa-with-SHA256 (1.2.840.10045.4.3.2)
        der_seq(&[der_oid(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02])])
    }

    fn der_ext(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
        let mut parts = vec![der_oid(oid)];
        if critical {
            parts.push(der_tlv(0x01, &[0xff]));
        }
        parts.push(der_tlv(0x04, value));
        der_seq(&parts)
    }

    fn der_validity(not_before_utc: &str, not_after_utc: &str) -> Vec<u8> {
        der_seq(&[
            der_tlv(0x17, not_before_utc.as_bytes()),
            der_tlv(0x17, not_after_utc.as_bytes()),
        ])
    }

    struct CertSpec<'a> {
        serial: u8,
        issuer_cn: &'a str,
        subject_cn: Option<&'a str>,
        not_before: &'a str,
        not_after: &'a str,
        subject_pub: &'a [u8],
        extensions: &'a [Vec<u8>],
    }

    fn sign_cert(spec: &CertSpec<'_>, issuer_key: &EcdsaKeyPair, rng: &SystemRandom) -> Vec<u8> {
        let version = der_tlv(0xa0, &der_tlv(0x02, &[0x02]));
        let serial_der = der_tlv(0x02, &[spec.serial]);
        let sig_alg = der_sig_alg_ecdsa_sha256();
        let issuer = der_cn(spec.issuer_cn);
        let validity = der_validity(spec.not_before, spec.not_after);
        let subject = match spec.subject_cn {
            Some(cn) => der_cn(cn),
            None => der_seq(&[]),
        };
        let spki = der_spki_p256(spec.subject_pub);
        let ext_wrap = der_tlv(0xa3, &der_seq(spec.extensions));

        let tbs = der_seq(&[
            version,
            serial_der,
            sig_alg.clone(),
            issuer,
            validity,
            subject,
            spki,
            ext_wrap,
        ]);
        let sig = issuer_key.sign(rng, &tbs).unwrap();
        der_seq(&[tbs, sig_alg, der_bit_string(sig.as_ref())])
    }

    fn pem_certificate(der: &[u8]) -> String {
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            BASE64.encode(der)
        )
    }

    struct TestFixture {
        root_der: Vec<u8>,
        inter_der: Vec<u8>,
        rekor_key_id: [u8; 32],
        rekor_pubkey: Vec<u8>,
        bundle_json: serde_json::Value,
        expected_version: Version,
        commit_sha: String,
        archive_name: String,
        archive_sha256: String,
    }

    #[derive(Clone)]
    struct FixtureOverrides<'a> {
        include_eku: bool,
        runner_env: &'a str,
        oidc_issuer: &'a str,
        source_repo: &'a str,
        san_uri: Option<&'a str>,
        duplicate_fulcio_ext: bool,
        integrated_time: u64,
        include_set: bool,
        include_checkpoint: bool,
        use_ed25519_rekor: bool,
    }

    impl Default for FixtureOverrides<'_> {
        fn default() -> Self {
            Self {
                include_eku: true,
                runner_env: RUNNER_ENV_GITHUB_HOSTED,
                oidc_issuer: OIDC_ISSUER,
                source_repo: REPO_URI,
                san_uri: None,
                duplicate_fulcio_ext: false,
                // 2026-06-15T12:05:00Z (inside leaf 12:00..12:10 window)
                integrated_time: 1_781_525_100,
                include_set: true,
                include_checkpoint: true,
                use_ed25519_rekor: false,
            }
        }
    }

    fn build_fixture(overrides: &FixtureOverrides<'_>) -> TestFixture {
        let rng = SystemRandom::new();
        let root_pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let root_key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, root_pkcs8.as_ref(), &rng)
                .unwrap();

        let inter_pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let inter_key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, inter_pkcs8.as_ref(), &rng)
                .unwrap();

        let leaf_pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let leaf_key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, leaf_pkcs8.as_ref(), &rng)
                .unwrap();

        let version = Version::parse_semver("0.2.60").unwrap();
        let commit_sha = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2".to_owned();
        let archive_name = "yt-music-gpui-0.2.60-x86_64-linux.tar.gz".to_owned();
        let archive_sha256 = "f".repeat(64);
        let expected_ref = format!("refs/tags/v{version}");
        let signer_uri = format!("{REPO_URI}/.github/workflows/release.yml@{expected_ref}");
        let san_uri = overrides.san_uri.unwrap_or(&signer_uri);

        // BasicConstraints CA:TRUE
        let bc_ca = der_ext(
            &[0x55, 0x1d, 0x13],
            true,
            &der_seq(&[der_tlv(0x01, &[0xff])]),
        );
        // EKU codeSigning
        let eku_cs = der_ext(
            &[0x55, 0x1d, 0x25],
            false,
            &der_seq(&[der_oid(EKU_CODE_SIGNING)]),
        );

        let root_der = sign_cert(
            &CertSpec {
                serial: 1,
                issuer_cn: "test-fulcio-root",
                subject_cn: Some("test-fulcio-root"),
                not_before: "250101000000Z",
                not_after: "350101000000Z",
                subject_pub: root_key.public_key().as_ref(),
                extensions: std::slice::from_ref(&bc_ca),
            },
            &root_key,
            &rng,
        );
        let inter_exts = [bc_ca, eku_cs.clone()];
        let inter_der = sign_cert(
            &CertSpec {
                serial: 2,
                issuer_cn: "test-fulcio-root",
                subject_cn: Some("test-fulcio-intermediate"),
                not_before: "250101000000Z",
                not_after: "350101000000Z",
                subject_pub: inter_key.public_key().as_ref(),
                extensions: &inter_exts,
            },
            &root_key,
            &rng,
        );

        let san_val = der_seq(&[der_tlv(0x86, san_uri.as_bytes())]);
        let mut leaf_exts = vec![
            der_ext(OID_SAN, true, &san_val),
            der_ext(
                OID_FULCIO_ISSUER_V2,
                false,
                &der_utf8(overrides.oidc_issuer),
            ),
            der_ext(OID_FULCIO_BUILD_SIGNER_URI, false, &der_utf8(&signer_uri)),
            der_ext(
                OID_FULCIO_RUNNER_ENV,
                false,
                &der_utf8(overrides.runner_env),
            ),
            der_ext(
                OID_FULCIO_SOURCE_REPO_URI,
                false,
                &der_utf8(overrides.source_repo),
            ),
            der_ext(OID_FULCIO_SOURCE_REPO_DIGEST, false, &der_utf8(&commit_sha)),
            der_ext(OID_FULCIO_SOURCE_REPO_REF, false, &der_utf8(&expected_ref)),
        ];
        if overrides.include_eku {
            leaf_exts.push(eku_cs);
        }
        if overrides.duplicate_fulcio_ext {
            leaf_exts.push(der_ext(
                OID_FULCIO_RUNNER_ENV,
                false,
                &der_utf8("self-hosted"),
            ));
        }

        // Leaf valid 2026-06-15T12:00:00Z .. 2026-06-15T12:10:00Z
        let leaf_der = sign_cert(
            &CertSpec {
                serial: 3,
                issuer_cn: "test-fulcio-intermediate",
                subject_cn: None,
                not_before: "260615120000Z",
                not_after: "260615121000Z",
                subject_pub: leaf_key.public_key().as_ref(),
                extensions: &leaf_exts,
            },
            &inter_key,
            &rng,
        );

        // In-toto SLSA v1 payload & DSSE signature
        let payload_json = serde_json::json!({
            "_type": INTOTO_STATEMENT_V1,
            "predicateType": SLSA_PROVENANCE_V1,
            "subject": [{
                "name": archive_name,
                "digest": { "sha256": archive_sha256 }
            }],
            "predicate": {}
        });
        let payload_bytes = serde_json::to_vec(&payload_json).unwrap();
        let pae = dsse_pae(DSSE_PAYLOAD_TYPE_INTOTO, &payload_bytes);
        let dsse_sig = leaf_key.sign(&rng, &pae).unwrap();

        // Rekor canonicalizedBody
        let verifier_b64 = BASE64.encode(pem_certificate(&leaf_der).as_bytes());
        let cb_json = serde_json::json!({
            "apiVersion": "0.0.1",
            "kind": "dsse",
            "spec": {
                "payloadHash": {
                    "algorithm": "sha256",
                    "value": sha256_hex(&payload_bytes)
                },
                "signatures": [{
                    "signature": BASE64.encode(dsse_sig.as_ref()),
                    "verifier": verifier_b64
                }]
            }
        });
        let cb_bytes = serde_json::to_vec(&cb_json).unwrap();
        let cb_b64 = BASE64.encode(&cb_bytes);

        // Build a 3-leaf Merkle tree where our leaf is at shard index 1, tree size 3:
        //   root = H(0x01 || H(0x01 || L0 || L1) || L2)
        //   proof for index 1: [L0, L2]
        let mut h_leaf = Sha256::new();
        h_leaf.update([0x00]);
        h_leaf.update(&cb_bytes);
        let l1: [u8; 32] = h_leaf.finalize().into();
        let l0 = [0x11_u8; 32];
        let l2 = [0x22_u8; 32];
        let mut h_left = Sha256::new();
        h_left.update([0x01]);
        h_left.update(l0);
        h_left.update(l1);
        let left: [u8; 32] = h_left.finalize().into();
        let mut h_root = Sha256::new();
        h_root.update([0x01]);
        h_root.update(left);
        h_root.update(l2);
        let merkle_root: [u8; 32] = h_root.finalize().into();

        // Rekor signing key (P-256 or Ed25519)
        type RekorSigner = Box<dyn Fn(&[u8]) -> Vec<u8>>;
        let (rekor_key_id, rekor_pubkey, sign_rekor): ([u8; 32], Vec<u8>, RekorSigner) =
            if overrides.use_ed25519_rekor {
                let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
                let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
                let pub_bytes = kp.public_key().as_ref().to_vec();
                let mut kh = Sha256::new();
                kh.update(b"rekor.test\n\x01");
                kh.update(&pub_bytes);
                let key_id: [u8; 32] = kh.finalize().into();
                (
                    key_id,
                    pub_bytes,
                    Box::new(move |msg| kp.sign(msg).as_ref().to_vec()),
                )
            } else {
                let pkcs8 =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
                let kp =
                    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                        .unwrap();
                let pub_bytes = kp.public_key().as_ref().to_vec();
                let key_id: [u8; 32] = Sha256::digest(&pub_bytes).into();
                (
                    key_id,
                    pub_bytes,
                    Box::new(move |msg| kp.sign(&rng, msg).unwrap().as_ref().to_vec()),
                )
            };

        let log_index = 42_u64;
        let integrated_time = overrides.integrated_time;
        let set_payload = format!(
            "{{\"body\":\"{cb_b64}\",\"integratedTime\":{integrated_time},\"logID\":\"{}\",\"logIndex\":{log_index}}}",
            encode_hex(&rekor_key_id)
        );
        let set_sig = sign_rekor(set_payload.as_bytes());

        let note_body = format!("rekor.test - 999\n3\n{}", BASE64.encode(merkle_root));
        let cp_sig = sign_rekor(format!("{note_body}\n").as_bytes());
        let mut raw_note_sig = Vec::with_capacity(4 + cp_sig.len());
        raw_note_sig.extend_from_slice(&rekor_key_id[..4]);
        raw_note_sig.extend_from_slice(&cp_sig);
        let checkpoint_envelope = format!(
            "{note_body}\n\n\u{2014} rekor.test {}\n",
            BASE64.encode(&raw_note_sig)
        );

        let mut proof_obj = serde_json::json!({
            "logIndex": "1",
            "rootHash": BASE64.encode(merkle_root),
            "treeSize": "3",
            "hashes": [BASE64.encode(l0), BASE64.encode(l2)]
        });
        if overrides.include_checkpoint {
            proof_obj["checkpoint"] = serde_json::json!({ "envelope": checkpoint_envelope });
        }

        let mut tlog_entry = serde_json::json!({
            "logIndex": log_index.to_string(),
            "logId": { "keyId": BASE64.encode(rekor_key_id) },
            "integratedTime": integrated_time.to_string(),
            "inclusionProof": proof_obj,
            "canonicalizedBody": cb_b64
        });
        if overrides.include_set {
            tlog_entry["inclusionPromise"] = serde_json::json!({
                "signedEntryTimestamp": BASE64.encode(&set_sig)
            });
        }

        let bundle_json = serde_json::json!({
            "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
            "verificationMaterial": {
                "certificate": { "rawBytes": BASE64.encode(&leaf_der) },
                "tlogEntries": [tlog_entry]
            },
            "dsseEnvelope": {
                "payload": BASE64.encode(&payload_bytes),
                "payloadType": DSSE_PAYLOAD_TYPE_INTOTO,
                "signatures": [{ "sig": BASE64.encode(dsse_sig.as_ref()) }]
            }
        });

        TestFixture {
            root_der,
            inter_der,
            rekor_key_id,
            rekor_pubkey,
            bundle_json,
            expected_version: version,
            commit_sha,
            archive_name,
            archive_sha256,
        }
    }

    impl TestFixture {
        fn verify_with(&self, bytes: &[u8], alg: RekorAlgorithm) -> Result<()> {
            let roots = [self.root_der.as_slice()];
            let inters = [self.inter_der.as_slice()];
            let tlogs = [RekorLogKey {
                origin: "rekor.test",
                key_id: self.rekor_key_id,
                algorithm: alg,
                public_key: self.rekor_pubkey.as_slice(),
                valid_start: 1_700_000_000,
                valid_end: None,
            }];
            let root = TrustedRoot {
                fulcio_roots: &roots,
                fulcio_intermediates: &inters,
                tlogs: &tlogs,
            };
            let expected = ExpectedProvenance {
                version: self.expected_version,
                commit_sha: &self.commit_sha,
                archive_name: &self.archive_name,
                archive_sha256: &self.archive_sha256,
            };
            verify_provenance_with_root(bytes, &expected, &root)
        }
    }

    fn flip_b64_byte(b64: &str) -> String {
        let mut raw = BASE64.decode(b64).unwrap();
        raw[0] ^= 0x01;
        BASE64.encode(raw)
    }

    #[test]
    fn verifies_valid_bundle_in_github_api_and_jsonl_formats() {
        let fx = build_fixture(&FixtureOverrides::default());

        // GitHub API wrapper with an unrelated release attestation before the SLSA bundle.
        let non_slsa = serde_json::json!({
            "verificationMaterial": {},
            "dsseEnvelope": {
                "payload": BASE64.encode(br#"{"_type":"https://in-toto.io/Statement/v1","predicateType":"https://in-toto.io/attestation/release/v0.2","subject":[]}"#),
                "payloadType": DSSE_PAYLOAD_TYPE_INTOTO,
                "signatures": []
            }
        });
        let api_json = serde_json::to_vec(&serde_json::json!({
            "attestations": [
                { "bundle": non_slsa },
                { "bundle": fx.bundle_json }
            ]
        }))
        .unwrap();
        fx.verify_with(&api_json, RekorAlgorithm::EcdsaP256Sha256)
            .unwrap();

        // Raw JSONL format
        let jsonl = format!(
            "{}\n{}\n",
            serde_json::to_string(&non_slsa).unwrap(),
            serde_json::to_string(&fx.bundle_json).unwrap()
        );
        fx.verify_with(jsonl.as_bytes(), RekorAlgorithm::EcdsaP256Sha256)
            .unwrap();
    }

    #[test]
    fn skips_rekor_v2_and_unparseable_records_in_api_response() {
        let fx = build_fixture(&FixtureOverrides::default());

        // Non-SLSA attestation recorded in Rekor v2 style (no integratedTime, no SET).
        let rekor_v2_non_slsa = serde_json::json!({
            "mediaType": "application/vnd.dev.sigstore.bundle.v0.3+json",
            "verificationMaterial": {
                "tlogEntries": [{
                    "logIndex": "42",
                    "logId": { "keyId": BASE64.encode(fx.rekor_key_id) },
                    "canonicalizedBody": BASE64.encode(b"{}")
                }]
            },
            "dsseEnvelope": {
                "payload": BASE64.encode(br#"{"_type":"https://in-toto.io/Statement/v1","predicateType":"https://spdx.dev/Document/v2.3","subject":[]}"#),
                "payloadType": DSSE_PAYLOAD_TYPE_INTOTO,
                "signatures": []
            }
        });
        // Future/unparseable record that does not match SigstoreBundle at all.
        let future_record = serde_json::json!({
            "mediaType": "application/vnd.dev.sigstore.bundle.v0.4+json",
            "futureMaterial": { "unsupported": true }
        });

        let api_json = serde_json::to_vec(&serde_json::json!({
            "attestations": [
                { "bundle": rekor_v2_non_slsa },
                { "bundle": future_record },
                { "bundle": fx.bundle_json }
            ]
        }))
        .unwrap();
        fx.verify_with(&api_json, RekorAlgorithm::EcdsaP256Sha256)
            .unwrap();

        // A SLSA v1 bundle whose only tlog entry omits integratedTime must still be rejected.
        let mut missing_time = fx.bundle_json.clone();
        missing_time["verificationMaterial"]["tlogEntries"][0]
            .as_object_mut()
            .unwrap()
            .remove("integratedTime");
        let rejected = serde_json::to_vec(&serde_json::json!({
            "attestations": [
                { "bundle": missing_time }
            ]
        }))
        .unwrap();
        assert!(
            fx.verify_with(&rejected, RekorAlgorithm::EcdsaP256Sha256)
                .is_err()
        );
    }

    #[test]
    fn verifies_rekor_v2_ed25519_with_set_and_signed_checkpoint() {
        let fx = build_fixture(&FixtureOverrides {
            include_set: true,
            include_checkpoint: true,
            use_ed25519_rekor: true,
            ..FixtureOverrides::default()
        });
        let raw = serde_json::to_vec(&fx.bundle_json).unwrap();
        fx.verify_with(&raw, RekorAlgorithm::Ed25519).unwrap();
    }

    #[test]
    fn rejects_checkpoint_only_without_set_and_proof_without_checkpoint() {
        // Checkpoint signs only (origin, tree_size, root_hash) and NOT integratedTime,
        // so omitting inclusionPromise leaves integratedTime unauthenticated and must fail.
        for use_ed25519 in [false, true] {
            let fx = build_fixture(&FixtureOverrides {
                include_set: false,
                include_checkpoint: true,
                use_ed25519_rekor: use_ed25519,
                ..FixtureOverrides::default()
            });
            let raw = serde_json::to_vec(&fx.bundle_json).unwrap();
            let alg = if use_ed25519 {
                RekorAlgorithm::Ed25519
            } else {
                RekorAlgorithm::EcdsaP256Sha256
            };
            assert!(
                fx.verify_with(&raw, alg).is_err(),
                "checkpoint-only bundle without SET must fail (ed25519={use_ed25519})"
            );
        }

        // An inclusion proof present without a signed checkpoint must also fail.
        let fx_no_cp = build_fixture(&FixtureOverrides {
            include_set: true,
            include_checkpoint: false,
            ..FixtureOverrides::default()
        });
        let raw_no_cp = serde_json::to_vec(&fx_no_cp.bundle_json).unwrap();
        assert!(
            fx_no_cp
                .verify_with(&raw_no_cp, RekorAlgorithm::EcdsaP256Sha256)
                .is_err()
        );

        // Malformed trailing line in checkpoint note must fail.
        let fx_valid = build_fixture(&FixtureOverrides::default());
        let mut malformed_cp = fx_valid.bundle_json.clone();
        let orig_cp =
            malformed_cp["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["checkpoint"]
                ["envelope"]
                .as_str()
                .unwrap()
                .to_owned();
        malformed_cp["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["checkpoint"]["envelope"] =
            serde_json::Value::String(format!("{orig_cp}garbage trailing line\n"));
        assert!(
            fx_valid
                .verify_with(
                    &serde_json::to_vec(&malformed_cp).unwrap(),
                    RekorAlgorithm::EcdsaP256Sha256
                )
                .is_err()
        );
    }

    #[test]
    fn rejects_tampered_signatures_rekor_proofs_and_expectations() {
        let fx = build_fixture(&FixtureOverrides::default());
        let raw = serde_json::to_vec(&fx.bundle_json).unwrap();

        // Wrong version / commit / archive name / archive sha256
        let roots = [fx.root_der.as_slice()];
        let inters = [fx.inter_der.as_slice()];
        let tlogs = [RekorLogKey {
            origin: "rekor.test",
            key_id: fx.rekor_key_id,
            algorithm: RekorAlgorithm::EcdsaP256Sha256,
            public_key: fx.rekor_pubkey.as_slice(),
            valid_start: 1_700_000_000,
            valid_end: None,
        }];
        let root = TrustedRoot {
            fulcio_roots: &roots,
            fulcio_intermediates: &inters,
            tlogs: &tlogs,
        };
        assert!(
            verify_provenance_with_root(
                &raw,
                &ExpectedProvenance {
                    version: Version::parse_semver("0.2.61").unwrap(),
                    commit_sha: &fx.commit_sha,
                    archive_name: &fx.archive_name,
                    archive_sha256: &fx.archive_sha256,
                },
                &root
            )
            .is_err()
        );
        assert!(
            verify_provenance_with_root(
                &raw,
                &ExpectedProvenance {
                    version: fx.expected_version,
                    commit_sha: &"0".repeat(40),
                    archive_name: &fx.archive_name,
                    archive_sha256: &fx.archive_sha256,
                },
                &root
            )
            .is_err()
        );
        assert!(
            verify_provenance_with_root(
                &raw,
                &ExpectedProvenance {
                    version: fx.expected_version,
                    commit_sha: &fx.commit_sha,
                    archive_name: "other.tar.gz",
                    archive_sha256: &fx.archive_sha256,
                },
                &root
            )
            .is_err()
        );
        assert!(
            verify_provenance_with_root(
                &raw,
                &ExpectedProvenance {
                    version: fx.expected_version,
                    commit_sha: &fx.commit_sha,
                    archive_name: &fx.archive_name,
                    archive_sha256: &"0".repeat(64),
                },
                &root
            )
            .is_err()
        );

        // Untrusted root (pinned Sigstore Public Good rejects synthetic CA)
        assert!(
            verify_provenance_bundle(
                &raw,
                &ExpectedProvenance {
                    version: fx.expected_version,
                    commit_sha: &fx.commit_sha,
                    archive_name: &fx.archive_name,
                    archive_sha256: &fx.archive_sha256,
                },
            )
            .is_err()
        );

        // Tampered DSSE signature
        let mut bad_sig = fx.bundle_json.clone();
        let orig_sig = bad_sig["dsseEnvelope"]["signatures"][0]["sig"]
            .as_str()
            .unwrap()
            .to_owned();
        bad_sig["dsseEnvelope"]["signatures"][0]["sig"] =
            serde_json::Value::String(flip_b64_byte(&orig_sig));
        assert!(
            fx.verify_with(
                &serde_json::to_vec(&bad_sig).unwrap(),
                RekorAlgorithm::EcdsaP256Sha256
            )
            .is_err()
        );

        // Tampered Rekor SET
        let mut bad_set = fx.bundle_json.clone();
        let orig_set = bad_set["verificationMaterial"]["tlogEntries"][0]["inclusionPromise"]
            ["signedEntryTimestamp"]
            .as_str()
            .unwrap()
            .to_owned();
        bad_set["verificationMaterial"]["tlogEntries"][0]["inclusionPromise"]["signedEntryTimestamp"] =
            serde_json::Value::String(flip_b64_byte(&orig_set));
        assert!(
            fx.verify_with(
                &serde_json::to_vec(&bad_set).unwrap(),
                RekorAlgorithm::EcdsaP256Sha256
            )
            .is_err()
        );

        // Tampered Merkle proof hash
        let mut bad_merkle = fx.bundle_json.clone();
        let orig_h =
            bad_merkle["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["hashes"][0]
                .as_str()
                .unwrap()
                .to_owned();
        bad_merkle["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["hashes"][0] =
            serde_json::Value::String(flip_b64_byte(&orig_h));
        assert!(
            fx.verify_with(
                &serde_json::to_vec(&bad_merkle).unwrap(),
                RekorAlgorithm::EcdsaP256Sha256
            )
            .is_err()
        );

        // Tampered checkpoint signature
        let mut bad_cp = fx.bundle_json.clone();
        let orig_cp = bad_cp["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]
            ["checkpoint"]["envelope"]
            .as_str()
            .unwrap()
            .to_owned();
        let (prefix, sig_b64) = orig_cp.trim_end().rsplit_once(' ').unwrap();
        bad_cp["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]["checkpoint"]["envelope"] =
            serde_json::Value::String(format!("{prefix} {}\n", flip_b64_byte(sig_b64)));
        assert!(
            fx.verify_with(
                &serde_json::to_vec(&bad_cp).unwrap(),
                RekorAlgorithm::EcdsaP256Sha256
            )
            .is_err()
        );

        // Missing tlogEntries
        let mut no_tlog = fx.bundle_json.clone();
        no_tlog["verificationMaterial"]["tlogEntries"] = serde_json::json!([]);
        assert!(
            fx.verify_with(
                &serde_json::to_vec(&no_tlog).unwrap(),
                RekorAlgorithm::EcdsaP256Sha256
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_policy_and_certificate_violations() {
        let cases = [
            FixtureOverrides {
                runner_env: "self-hosted",
                ..FixtureOverrides::default()
            },
            FixtureOverrides {
                oidc_issuer: "https://evil.example",
                ..FixtureOverrides::default()
            },
            FixtureOverrides {
                source_repo: "https://github.com/evil/yt-music-gpui",
                ..FixtureOverrides::default()
            },
            FixtureOverrides {
                san_uri: Some(
                    "https://github.com/AksharP5/yt-music-gpui/.github/workflows/other.yml@refs/tags/v0.2.60",
                ),
                ..FixtureOverrides::default()
            },
            FixtureOverrides {
                include_eku: false,
                ..FixtureOverrides::default()
            },
            FixtureOverrides {
                duplicate_fulcio_ext: true,
                ..FixtureOverrides::default()
            },
            // Before leaf notBefore (2026-06-15T11:59:59Z)
            FixtureOverrides {
                integrated_time: 1_781_524_799,
                ..FixtureOverrides::default()
            },
            // After leaf notAfter (2026-06-15T12:10:01Z)
            FixtureOverrides {
                integrated_time: 1_781_525_401,
                ..FixtureOverrides::default()
            },
            // Neither SET nor signed checkpoint
            FixtureOverrides {
                include_set: false,
                include_checkpoint: false,
                ..FixtureOverrides::default()
            },
        ];

        for (index, overrides) in cases.iter().enumerate() {
            let fx = build_fixture(overrides);
            let raw = serde_json::to_vec(&fx.bundle_json).unwrap();
            assert!(
                fx.verify_with(&raw, RekorAlgorithm::EcdsaP256Sha256)
                    .is_err(),
                "policy violation case {index} unexpectedly passed"
            );
        }
    }

    #[test]
    fn pinned_sigstore_public_good_root_parses_cleanly() {
        let root_der = CertificateDer::from(FULCIO_ROOT_CA_DER);
        webpki::anchor_from_trusted_cert(&root_der).unwrap();
        assert_eq!(
            sha256_hex(FULCIO_ROOT_CA_DER),
            "3ba7b6cc4e95469d4d334b49cb257ad8537076fa84b0ca87ff4ecfe6a54680c1"
        );
        assert_eq!(
            sha256_hex(FULCIO_INTERMEDIATE_CA_DER),
            "15d795348226b4649f750f5802592c393bee7cc53c3b86982175b7ad087efe47"
        );
    }

    #[test]
    #[ignore = "fetches live v0.2.59 attestations from api.github.com to verify pinned Sigstore trust root"]
    fn live_v0_2_59_linux_and_macos_attestations_verify_natively() {
        let client = super::super::release::download_client().unwrap();
        let version = Version::parse_semver("0.2.59").unwrap();
        let commit_sha = "28280dbbc7f443daa589e603101fbe54072cb82c";
        let assets = [
            (
                "yt-music-gpui-0.2.59-x86_64-linux.tar.gz",
                "6cf71057ae03a89b1fe09d90af517f0247ce4384efa4a918353adb9df2aa059a",
            ),
            (
                "yt-music-gpui-0.2.59-aarch64-macos.dmg",
                "eb3776a253d8741cdd50bcd9de608e05fc97468f31ebbbd48c01b45727cadcec",
            ),
        ];

        for (archive_name, archive_sha256) in assets {
            let url = format!(
                "{}/attestations/sha256:{archive_sha256}",
                super::super::release::GITHUB_API_BASE
            );
            let bytes = client
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json")
                .send()
                .unwrap()
                .bytes()
                .unwrap();

            verify_provenance_bundle(
                &bytes,
                &ExpectedProvenance {
                    version,
                    commit_sha,
                    archive_name,
                    archive_sha256,
                },
            )
            .unwrap();

            // Tampering any expected release identity field must fail.
            assert!(
                verify_provenance_bundle(
                    &bytes,
                    &ExpectedProvenance {
                        version: Version::parse_semver("0.2.60").unwrap(),
                        commit_sha,
                        archive_name,
                        archive_sha256,
                    },
                )
                .is_err()
            );
            assert!(
                verify_provenance_bundle(
                    &bytes,
                    &ExpectedProvenance {
                        version,
                        commit_sha: &"0".repeat(40),
                        archive_name,
                        archive_sha256,
                    },
                )
                .is_err()
            );
            assert!(
                verify_provenance_bundle(
                    &bytes,
                    &ExpectedProvenance {
                        version,
                        commit_sha,
                        archive_name: "wrong-asset.tar.gz",
                        archive_sha256,
                    },
                )
                .is_err()
            );
            assert!(
                verify_provenance_bundle(
                    &bytes,
                    &ExpectedProvenance {
                        version,
                        commit_sha,
                        archive_name,
                        archive_sha256: &"0".repeat(64),
                    },
                )
                .is_err()
            );

            // Tampering DSSE signature, DSSE payload, or Rekor SET on the live bundle must fail.
            let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let expected = ExpectedProvenance {
                version,
                commit_sha,
                archive_name,
                archive_sha256,
            };

            let mut bad_sig = parsed.clone();
            let orig_sig =
                bad_sig["attestations"][1]["bundle"]["dsseEnvelope"]["signatures"][0]["sig"]
                    .as_str()
                    .unwrap()
                    .to_owned();
            bad_sig["attestations"][1]["bundle"]["dsseEnvelope"]["signatures"][0]["sig"] =
                serde_json::Value::String(flip_b64_byte(&orig_sig));
            assert!(
                verify_provenance_bundle(&serde_json::to_vec(&bad_sig).unwrap(), &expected)
                    .is_err()
            );

            let mut bad_payload = parsed.clone();
            let mut raw_payload = BASE64
                .decode(
                    bad_payload["attestations"][1]["bundle"]["dsseEnvelope"]["payload"]
                        .as_str()
                        .unwrap(),
                )
                .unwrap();
            raw_payload.push(b' ');
            bad_payload["attestations"][1]["bundle"]["dsseEnvelope"]["payload"] =
                serde_json::Value::String(BASE64.encode(raw_payload));
            assert!(
                verify_provenance_bundle(&serde_json::to_vec(&bad_payload).unwrap(), &expected)
                    .is_err()
            );

            let mut bad_set = parsed.clone();
            let orig_set = bad_set["attestations"][1]["bundle"]["verificationMaterial"]
                ["tlogEntries"][0]["inclusionPromise"]["signedEntryTimestamp"]
                .as_str()
                .unwrap()
                .to_owned();
            bad_set["attestations"][1]["bundle"]["verificationMaterial"]["tlogEntries"][0]["inclusionPromise"]
                ["signedEntryTimestamp"] = serde_json::Value::String(flip_b64_byte(&orig_set));
            assert!(
                verify_provenance_bundle(&serde_json::to_vec(&bad_set).unwrap(), &expected)
                    .is_err()
            );
        }
    }
}
