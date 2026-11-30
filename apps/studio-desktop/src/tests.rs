use crate::api::{
    ApiClient, ApiReply, CredentialProvider, ImageGenerationRequest, Profile, ProfileUpdate,
    decode_job_receipt,
};
use serde_json::json;
use std::sync::Arc;
use zeroize::Zeroizing;

#[test]
fn null_text_model_and_profile_capabilities_round_trip() {
    let profile: Profile = serde_json::from_value(json!({
        "id": "default",
        "textModel": null,
        "models": {
            "gpt-image-2.1": {
                "sizes": ["1024x1024"],
                "sizeTable": {"1:1": {"standard": "1024x1024"}},
                "supportsCustomSize": true,
                "gifSupport": true,
                "extraBody": {"style": "natural"}
            }
        }
    }))
    .unwrap();
    assert_eq!(profile.text_model, None);
    let caps = profile.models.get("gpt-image-2.1").unwrap();
    assert_eq!(caps.sizes, vec!["1024x1024".to_owned()]);
    assert_eq!(caps.size_table["1:1"]["standard"], "1024x1024");
    assert!(caps.supports_custom_size);
    assert!(caps.gif_support);

    let payload = serde_json::to_value(ProfileUpdate {
        label: String::new(),
        provider: String::new(),
        base_url: String::new(),
        model: String::new(),
        text_model: profile.text_model,
        models: profile.models,
    })
    .unwrap();
    assert!(payload["textModel"].is_null());
    assert_eq!(payload["models"]["gpt-image-2.1"]["sizeTable"]["1:1"]["standard"], "1024x1024");
}

#[test]
fn generation_payload_forwards_exact_size_and_json_extension() {
    let request = ImageGenerationRequest {
        profile_id: "local-test".into(),
        model: "test-model".into(),
        prompt: "payload-only test".into(),
        size: "1536x1024".into(),
        quality: None,
        output_format: Some("png".into()),
        frame_count: None,
        frame_duration_ms: None,
        extra_body: Some(json!({"seed": 7})),
        count: None,
    };
    let payload = serde_json::to_value(request).unwrap();
    assert_eq!(payload["size"], "1536x1024");
    assert_eq!(payload["outputFormat"], "png");
    assert_eq!(payload["extraBody"]["seed"], 7);
    assert!(payload.get("frameCount").is_none());
}

#[test]
fn job_receipt_reads_state_and_artifact_ids_from_data() {
    let reply = ApiReply {
        http_status: 202,
        body: json!({
            "status": "accepted",
            "data": {
                "jobId": "00000000-0000-0000-0000-000000000001",
                "state": "queued",
                "artifacts": [{
                    "assetId": "00000000-0000-0000-0000-000000000002",
                    "mediaType": "image/gif",
                    "bytes": 12
                }]
            }
        }),
        request_id: None,
        downloaded_asset: None,
        thumbnail_preview: None,
    };
    let receipt = decode_job_receipt(&reply).unwrap();
    assert_eq!(receipt.job_id, "00000000-0000-0000-0000-000000000001");
    assert_eq!(receipt.state, "queued");
    assert_eq!(receipt.artifacts[0].asset_id, "00000000-0000-0000-0000-000000000002");
    assert!(receipt.artifacts[0].width.is_none());
}

#[test]
fn gif_signature_can_be_verified_before_preview() {
    assert!(matches!(
        image::guess_format(b"GIF89a"),
        Ok(image::ImageFormat::Gif)
    ));
}

#[test]
fn api_client_rejects_non_loopback_origins_without_sending_requests() {
    let credentials: Arc<dyn CredentialProvider> = Arc::new(NoCredentials);
    assert!(ApiClient::new("http://127.0.0.1:47321", credentials.clone()).is_ok());
    assert!(ApiClient::new("http://[::1]:47321", credentials.clone()).is_ok());
    assert!(ApiClient::new("http://localhost:47321", credentials.clone()).is_err());
    assert!(ApiClient::new("http://user:pass@127.0.0.1:47321", credentials.clone()).is_err());
    assert!(ApiClient::new("https://example.com", credentials.clone()).is_err());
    assert!(ApiClient::new("http://127.0.0.1:47321/path", credentials).is_err());
}

struct NoCredentials;

impl CredentialProvider for NoCredentials {
    fn pairing_token(&self) -> Option<Zeroizing<String>> {
        None
    }
}
/// 卡片标题用中间省略：头尾都要留住，因为同批图的区别常在尾部。
///
/// 踩过：四张卡片的提示词是 `test image image-09f67d00…` / `…-3ab2d70d…` 这种形状，
/// 尾部截断后看起来一模一样，用户分不出哪张是哪张。
#[test]
fn middle_truncation_keeps_both_the_start_and_the_distinguishing_tail() {
    let long = "test image image-09f67d00abcd";
    let shown = crate::app::truncate_middle_for_test(long, 20);
    assert!(shown.starts_with("test image"), "头部要留住：{shown}");
    assert!(shown.ends_with("abcd"), "尾部要留住（区分就在这儿）：{shown}");
    assert!(shown.contains('…'), "中间要省略：{shown}");
    assert!(shown.chars().count() <= 20, "不能超过预算：{shown}");

    // 短文本原样返回，不加省略号。
    assert_eq!(crate::app::truncate_middle_for_test("short", 20), "short");
    // 恰好等于预算时也不该加省略号。
    let exact: String = "a".repeat(20);
    assert_eq!(crate::app::truncate_middle_for_test(&exact, 20), exact);
}