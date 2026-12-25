use std::{cell::Cell, collections::BTreeMap, fs::File, io::Read};

use autofactum_workflow_schema::{
    ArtifactPolicy, IMPLEMENTATION_ARTIFACT_VERSION, ImplementationArtifact, InspectedArtifactBase,
    ReviewArtifact, TextChange, prepare_implementation_artifact,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

use super::*;

const REPOSITORY: &str = "example/project";
const BASE: &str = "0123456789012345678901234567890123456789";

struct Policy(bool);

impl ArtifactGuard for Policy {
    fn allows_repository(&self, repository: &str) -> bool {
        repository == REPOSITORY
    }

    fn allows_text_path(&self, _repository: &str, path: &str) -> bool {
        path == "new.txt"
    }

    fn allows_review_artifact(&self, repository: &str, name: &str) -> bool {
        self.0 && repository == REPOSITORY && name == "review"
    }

    fn scan_bytes(&self, _: &[u8]) -> Result<(), ArtifactError> {
        Ok(())
    }
}

struct Ocr {
    calls: Cell<usize>,
    result: Result<Vec<u8>, ScanFailure>,
}

impl VisibleTextReader for Ocr {
    fn read_text(&self, mut ppm: File) -> Result<Vec<u8>, ScanFailure> {
        self.calls.set(self.calls.get() + 1);
        let mut magic = [0; 3];
        ppm.read_exact(&mut magic).unwrap();
        assert_eq!(&magic, b"P6\n");
        self.result.clone()
    }
}

fn prepare(
    bytes: &[u8],
    media_type: &str,
    policy: &Policy,
    scanner: &impl SecretScanner,
    ocr: &impl VisibleTextReader,
) -> Result<(), ArtifactError> {
    let input = ImplementationArtifact {
        api_version: IMPLEMENTATION_ARTIFACT_VERSION.into(),
        repository: REPOSITORY.into(),
        base_sha: BASE.into(),
        changes: vec![TextChange::Add {
            path: "new.txt".into(),
            content: "clean".into(),
        }],
        review_artifacts: vec![ReviewArtifact {
            name: "review".into(),
            media_type: media_type.into(),
            size_bytes: bytes.len(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            content_base64: STANDARD.encode(bytes),
        }],
    };
    let result = prepare_implementation_artifact(
        &input,
        &InspectedArtifactBase {
            repository: REPOSITORY,
            inspected_sha: BASE,
            live_sha: BASE,
            entries: &BTreeMap::new(),
        },
        &ArtifactPolicy::default(),
        &ReviewEvidenceGuard::new(policy, scanner, ocr),
    )?;
    assert_eq!(result.review_artifacts()[0].bytes(), bytes);
    assert!(!result.changed_files().contains_key("review"));
    Ok(())
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&[0, 0, 0, 255, 255, 255, 255, 100])
        .unwrap();
    writer.finish().unwrap();
    bytes
}

fn webp() -> Vec<u8> {
    let mut bytes = Vec::new();
    image_webp::WebPEncoder::new(&mut bytes)
        .encode(&[0, 0, 0, 255, 255, 255], 2, 1, image_webp::ColorType::Rgb8)
        .unwrap();
    bytes
}

#[test]
fn accepts_still_extended_webp_and_rejects_unsupported_webp_metadata() {
    let mut extended = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut extended);
    let mut params = image_webp::EncoderParams::default();
    params.use_lossy = true;
    encoder.set_params(params);
    encoder
        .encode(
            &vec![100; 16 * 16 * 4],
            16,
            16,
            image_webp::ColorType::Rgba8,
        )
        .unwrap();
    assert_eq!(&extended[12..16], b"VP8X");

    let ocr = clean_ocr();
    let rules = rules();
    let policy = Policy(true);
    let validate = |bytes: &[u8]| prepare(bytes, "image/webp", &policy, &rules, &ocr);
    validate(&extended).unwrap();
    assert_eq!(ocr.calls.get(), 2);

    let mut annotated = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut annotated);
    encoder.set_xmp_metadata(b"<example/>".to_vec());
    encoder
        .encode(&[255; 3], 1, 1, image_webp::ColorType::Rgb8)
        .unwrap();
    assert_eq!(validate(&annotated), Err(ArtifactError::ScannerUnavailable));

    let mut oversized = extended.clone();
    oversized[24..27].copy_from_slice(&[0, 0x10, 0]); // width 4,097
    assert_eq!(validate(&oversized), Err(ArtifactError::SizeExceeded));
    extended[20] |= 0x02; // container declares animation
    assert_eq!(validate(&extended), Err(ArtifactError::BinaryRejected));
    assert_eq!(ocr.calls.get(), 2);
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend(kind);
    chunk.extend(data);
    chunk.extend(crc32fast::hash(&chunk[4..]).to_be_bytes());
    chunk
}

fn append_png_chunk(bytes: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    let end = bytes.len() - 12; // insert after pixel data, just before IEND
    bytes.splice(end..end, png_chunk(kind, data));
}

fn clean_ocr() -> Ocr {
    Ocr {
        calls: Cell::new(0),
        result: Ok(b"clean".to_vec()),
    }
}

fn rules() -> SecretRules {
    SecretRules::compile(&["synthetic-sensitive-value"]).unwrap()
}

#[test]
fn accepts_only_authorized_evidence_and_scans_both_alpha_backgrounds() {
    let ocr = clean_ocr();
    assert_eq!(
        prepare(b"garbage", "image/png", &Policy(false), &rules(), &ocr),
        Err(ArtifactError::PolicyDenied)
    );
    assert_eq!(ocr.calls.get(), 0);
    prepare(&png(), "image/png", &Policy(true), &rules(), &ocr).unwrap();
    assert_eq!(ocr.calls.get(), 2);
    prepare(&webp(), "image/webp", &Policy(true), &rules(), &ocr).unwrap();
    assert_eq!(ocr.calls.get(), 3);
}

#[test]
fn rejects_disguised_corrupt_trailing_and_oversized_images_before_ocr() {
    let ocr = clean_ocr();
    let policy = Policy(true);
    let rules = rules();
    let validate = |bytes: &[u8], media| prepare(bytes, media, &policy, &rules, &ocr);
    assert_eq!(
        validate(&webp(), "image/png"),
        Err(ArtifactError::BinaryRejected)
    );
    let mut bad_png = png();
    let idat = bad_png.windows(4).position(|w| w == b"IDAT").unwrap();
    let len = u32::from_be_bytes(bad_png[idat - 4..idat].try_into().unwrap()) as usize;
    // Invalid compressed pixel stream, valid container CRC.
    bad_png.splice(idat - 4..idat + len + 4, png_chunk(b"IDAT", &[0; 8]));
    assert_eq!(
        validate(&bad_png, "image/png"),
        Err(ArtifactError::BinaryRejected)
    );
    let mut trailing = png();
    trailing.push(0);
    assert_eq!(
        validate(&trailing, "image/png"),
        Err(ArtifactError::BinaryRejected)
    );
    let mut bad_webp = webp();
    bad_webp[20] ^= 0xff; // VP8L signature
    assert_eq!(
        validate(&bad_webp, "image/webp"),
        Err(ArtifactError::BinaryRejected)
    );
    let mut trailing = webp();
    trailing.push(0);
    assert_eq!(
        validate(&trailing, "image/webp"),
        Err(ArtifactError::BinaryRejected)
    );
    for (width, height) in [(4097_u32, 1_u32), (4096, 4096)] {
        let mut large = png();
        let mut header = large[16..29].to_vec();
        header[..4].copy_from_slice(&width.to_be_bytes());
        header[4..8].copy_from_slice(&height.to_be_bytes());
        large.splice(8..33, png_chunk(b"IHDR", &header));
        assert_eq!(
            validate(&large, "image/png"),
            Err(ArtifactError::SizeExceeded)
        );
    }
    assert_eq!(
        validate(&vec![0; 5 * 1024 * 1024 + 1], "image/webp"),
        Err(ArtifactError::SizeExceeded)
    );
    assert_eq!(ocr.calls.get(), 0);
}

#[test]
fn rejects_raw_metadata_and_visible_secrets_without_echoing_them() {
    let policy = Policy(true);
    let mut bytes = png();
    append_png_chunk(&mut bytes, b"tEXt", b"Comment\0synthetic-sensitive-value");
    assert_eq!(
        prepare(&bytes, "image/png", &policy, &rules(), &clean_ocr()),
        Err(ArtifactError::SecretDetected)
    );
    // Anchored rules match the extracted field, but not the whole image.
    let field_rule = SecretRules::compile(&["^synthetic-sensitive-value$"]).unwrap();
    assert_eq!(
        prepare(&bytes, "image/png", &policy, &field_rule, &clean_ocr()),
        Err(ArtifactError::SecretDetected)
    );

    let ocr = Ocr {
        calls: Cell::new(0),
        result: Ok(b"synthetic-sensitive-value".to_vec()),
    };
    let error = prepare(&webp(), "image/webp", &policy, &rules(), &ocr).unwrap_err();
    assert_eq!(ocr.calls.get(), 1);
    assert_eq!(error.code(), "secret_detected");
    assert!(!format!("{error:?} {error}").contains("synthetic-sensitive-value"));
}

#[test]
fn refuses_uncertainty_from_metadata_ocr_or_secret_scanner() {
    let policy = Policy(true);
    let mut bytes = png();
    append_png_chunk(&mut bytes, b"zTXt", b"Comment\0\0unscannable");
    assert_eq!(
        prepare(&bytes, "image/png", &policy, &rules(), &clean_ocr()),
        Err(ArtifactError::ScannerUnavailable)
    );
    for result in [
        Err(ScanFailure::Unavailable),
        Ok(vec![0xff]),
        Ok(vec![b'a'; 262145]),
    ] {
        let ocr = Ocr {
            calls: Cell::new(0),
            result,
        };
        assert_eq!(
            prepare(&png(), "image/png", &policy, &rules(), &ocr),
            Err(ArtifactError::ScannerUnavailable)
        );
        assert_eq!(ocr.calls.get(), 1);
    }
    struct Unavailable;
    impl SecretScanner for Unavailable {
        fn scan(&self, bytes: &[u8]) -> Result<(), ScanFailure> {
            if bytes.starts_with(b"RIFF") {
                Err(ScanFailure::Unavailable)
            } else {
                Ok(())
            }
        }
    }
    let ocr = clean_ocr();
    assert_eq!(
        prepare(&webp(), "image/webp", &policy, &Unavailable, &ocr),
        Err(ArtifactError::ScannerUnavailable)
    );
    assert_eq!(ocr.calls.get(), 0);
    assert!(SecretRules::compile(&[]).is_err());
    assert!(SecretRules::compile(&["foo|"]).is_err());

    let temp = tempfile::tempdir().unwrap();
    let missing = Tesseract::new(temp.path().join("missing"), temp.path().into()).unwrap();
    assert_eq!(
        prepare(&webp(), "image/webp", &policy, &rules(), &missing),
        Err(ArtifactError::ScannerUnavailable)
    );
}

#[test]
#[ignore = "requires real Tesseract, English data and generated fixtures; see scripts/smoke-evidence-ocr.sh"]
fn real_tesseract_scans_review_evidence() {
    let path = |key| std::path::PathBuf::from(std::env::var_os(key).expect(key));
    let executable = path("AUTOFACUM_EVIDENCE_TESSERACT");
    let ocr = Tesseract::new(executable.clone(), path("AUTOFACUM_EVIDENCE_TESSDATA")).unwrap();
    let empty = tempfile::tempdir().unwrap();
    let missing_data = Tesseract::new(executable, empty.path().into()).unwrap();
    let fixtures = path("AUTOFACUM_OCR_FIXTURES");
    let policy = Policy(true);
    let marker = SecretRules::compile(&["SYNTHETIC PRIVATE MARKER"]).unwrap();
    let clean_control = SecretRules::compile(&["REVIEW PREVIEW READY"]).unwrap();
    for (extension, media) in [("png", "image/png"), ("webp", "image/webp")] {
        for mode in ["opaque", "alpha-on-white", "alpha-on-black"] {
            let read = |label| {
                std::fs::read(fixtures.join(format!("{mode}-{label}.{extension}"))).unwrap()
            };
            let clean = read("clean");
            let secret = read("secret");
            for bytes in [&clean, &secret] {
                // The marker must only be detectable in the rendered text.
                assert_eq!(marker.scan(bytes), Ok(()), "{extension}/{mode}");
                assert_eq!(clean_control.scan(bytes), Ok(()), "{extension}/{mode}");
            }
            assert_eq!(
                prepare(&clean, media, &policy, &marker, &ocr),
                Ok(()),
                "{extension}/{mode}: sanitized"
            );
            assert_eq!(
                prepare(&clean, media, &policy, &clean_control, &ocr),
                Err(ArtifactError::SecretDetected),
                "{extension}/{mode}: sanitized OCR control"
            );
            assert_eq!(
                prepare(&secret, media, &policy, &marker, &ocr),
                Err(ArtifactError::SecretDetected),
                "{extension}/{mode}: visible synthetic marker"
            );
            assert_eq!(
                prepare(&clean, media, &policy, &marker, &missing_data),
                Err(ArtifactError::ScannerUnavailable),
                "{extension}/{mode}: missing English data"
            );
        }
    }
}
