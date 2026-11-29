// Adapted from dsh-comfyui-panel (MIT), index.js graph() and DEFAULTS.
// The source package declares MIT in package.json and carries no separate copyright notice.
// Graph assembly only: no process launch and no local file staging.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub const WORKFLOW_ID: &str = "danfang";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DanfangParams {
    pub mode: String,
    pub prompt: String,
    pub negative: String,
    pub ckpt: String,
    pub width: u32,
    pub height: u32,
    pub steps: u32,
    pub cfg: f64,
    pub sampler: String,
    pub scheduler: String,
    pub denoise: f64,
    pub seed: i64,
    pub batch: u32,
    pub init_image: String,
    pub ipa_on: bool,
    pub ipa_ref: String,
    pub ipa_weight: f64,
    pub prefix: String,
}
impl Default for DanfangParams {
    fn default() -> Self {
        Self {
        mode:"txt2img".into(), prompt:String::new(),
        negative:"lowres, worst quality, low quality, jpeg artifacts, bad anatomy, bad hands, extra digits, fewer digits, signature, watermark, username, text, error".into(),
        ckpt:"animagine-xl-3.1.safetensors".into(), width:896, height:1152, steps:32, cfg:6.0,
        sampler:"dpmpp_2m".into(), scheduler:"karras".into(), denoise:1.0, seed:-1,
        batch:1, init_image:String::new(), ipa_on:false, ipa_ref:String::new(), ipa_weight:0.35, prefix:"yq-panel".into()
    }
    }
}

/// Builds the ComfyUI API graph represented by the source plugin's graph().
/// Optional names refer to already staged ComfyUI input files; staging is caller-owned.
pub fn graph(
    p: &DanfangParams,
    input_image_name: Option<&str>,
    ipa_reference_name: Option<&str>,
) -> Result<(Value, u64), &'static str> {
    if p.mode == "img2img" && !p.init_image.is_empty() && input_image_name.is_none() {
        return Err("img2img requires a staged ComfyUI input filename");
    }
    if p.ipa_on && !p.ipa_ref.is_empty() && ipa_reference_name.is_none() {
        return Err("IPAdapter requires a staged ComfyUI reference filename");
    }
    let seed = if p.seed >= 0 {
        p.seed as u64
    } else {
        (Uuid::new_v4().as_u128() % 1_000_000_000_000_000) as u64
    };
    let mut g = json!({
        "1":{"class_type":"CheckpointLoaderSimple","inputs":{"ckpt_name":p.ckpt}},
        "6":{"class_type":"CLIPTextEncode","inputs":{"text":p.prompt,"clip":["1",1]}},
        "7":{"class_type":"CLIPTextEncode","inputs":{"text":p.negative,"clip":["1",1]}},
        "9":{"class_type":"KSampler","inputs":{"seed":seed,"steps":p.steps,"cfg":p.cfg,"sampler_name":p.sampler,"scheduler":p.scheduler,"denoise":if p.mode == "img2img" {p.denoise} else {1.0},"model":["1",0],"positive":["6",0],"negative":["7",0],"latent_image":["8",0]}},
        "10":{"class_type":"VAEDecodeTiled","inputs":{"samples":["9",0],"vae":["1",2],"tile_size":512,"overlap":64,"temporal_size":64,"temporal_overlap":8}},
        "12":{"class_type":"SaveImage","inputs":{"filename_prefix":p.prefix,"images":["10",0]}}
    });
    if p.mode == "img2img" && !p.init_image.is_empty() {
        if let Some(name) = input_image_name {
            g["4"] = json!({"class_type":"LoadImage","inputs":{"image":name}});
            g["11"] = json!({"class_type":"VAEEncode","inputs":{"pixels":["4",0],"vae":["1",2]}});
            g["8"] = json!({"class_type":"RepeatLatentBatch","inputs":{"samples":["11",0],"amount":p.batch.max(1)}});
        } else {
            g["8"] = empty_latent(p);
        }
    } else {
        g["8"] = empty_latent(p);
    }
    if p.ipa_on && !p.ipa_ref.is_empty() {
        if let Some(name) = ipa_reference_name {
            g["2"] = json!({"class_type":"IPAdapterModelLoader","inputs":{"ipadapter_file":"ip-adapter-plus_sdxl_vit-h.safetensors"}});
            g["3"] = json!({"class_type":"CLIPVisionLoader","inputs":{"clip_name":"CLIP-ViT-bigG-14.safetensors"}});
            g["5"] = json!({"class_type":"LoadImage","inputs":{"image":name}});
            g["13"] = json!({"class_type":"IPAdapterAdvanced","inputs":{"model":["1",0],"ipadapter":["2",0],"image":["5",0],"clip_vision":["3",0],"weight":p.ipa_weight,"weight_type":"linear","combine_embeds":"concat","start_at":0,"end_at":1,"embeds_scaling":"V only"}});
            g["9"]["inputs"]["model"] = json!(["13", 0]);
        }
    }
    Ok((g, seed))
}
fn empty_latent(p: &DanfangParams) -> Value {
    json!({"class_type":"EmptyLatentImage","inputs":{"width":p.width,"height":p.height,"batch_size":p.batch.max(1)}})
}

#[cfg(test)]
mod tests {
    use super::*;
    // Expected API graph fixture distilled from deterministic source graph() output.
    #[test]
    fn txt2img_nodes_and_edges_match_source_fixture() {
        let p = DanfangParams {
            prompt: "p".into(),
            seed: 42,
            ..Default::default()
        };
        let (g, seed) = graph(&p, None, None).unwrap();
        assert_eq!(seed, 42);
        assert_eq!(
            g.as_object().unwrap().keys().cloned().collect::<Vec<_>>(),
            vec!["1", "10", "12", "6", "7", "8", "9"]
        );
        assert_eq!(g["1"]["class_type"], "CheckpointLoaderSimple");
        assert_eq!(g["6"]["class_type"], "CLIPTextEncode");
        assert_eq!(g["7"]["class_type"], "CLIPTextEncode");
        assert_eq!(g["8"]["class_type"], "EmptyLatentImage");
        assert_eq!(g["9"]["class_type"], "KSampler");
        assert_eq!(g["10"]["class_type"], "VAEDecodeTiled");
        assert_eq!(g["12"]["class_type"], "SaveImage");
        assert_eq!(g["9"]["inputs"]["seed"], 42);
        assert_eq!(g["9"]["inputs"]["steps"], 32);
        assert_eq!(g["9"]["inputs"]["cfg"], 6.0);
        assert_eq!(g["9"]["inputs"]["sampler_name"], "dpmpp_2m");
        assert_eq!(g["9"]["inputs"]["scheduler"], "karras");
        assert_eq!(g["9"]["inputs"]["denoise"], 1.0);
        assert_eq!(
            g["1"]["inputs"]["ckpt_name"],
            "animagine-xl-3.1.safetensors"
        );
        assert_eq!(g["6"]["inputs"]["clip"], json!(["1", 1]));
        assert_eq!(g["7"]["inputs"]["clip"], json!(["1", 1]));
        assert_eq!(g["9"]["inputs"]["model"], json!(["1", 0]));
        assert_eq!(g["9"]["inputs"]["positive"], json!(["6", 0]));
        assert_eq!(g["9"]["inputs"]["negative"], json!(["7", 0]));
        assert_eq!(g["9"]["inputs"]["latent_image"], json!(["8", 0]));
        assert_eq!(g["10"]["inputs"]["samples"], json!(["9", 0]));
        assert_eq!(g["10"]["inputs"]["vae"], json!(["1", 2]));
        assert_eq!(g["12"]["inputs"]["images"], json!(["10", 0]));
        assert_eq!(
            g["8"]["inputs"],
            json!({"width":896,"height":1152,"batch_size":1})
        );
    }
    #[test]
    fn declared_image_inputs_require_explicit_staged_names() {
        let img = DanfangParams {
            mode: "img2img".into(),
            init_image: "source.png".into(),
            ..Default::default()
        };
        assert!(graph(&img, None, None).is_err());
        let ipa = DanfangParams {
            ipa_on: true,
            ipa_ref: "reference.png".into(),
            ..Default::default()
        };
        assert!(graph(&ipa, None, None).is_err());
    }
    #[test]
    fn img2img_and_adapter_edges_match_source() {
        let p = DanfangParams {
            mode: "img2img".into(),
            init_image: "set.png".into(),
            ipa_on: true,
            ipa_ref: "ref.png".into(),
            seed: 7,
            ..Default::default()
        };
        let (g, _) = graph(&p, Some("set.png"), Some("ref.png")).unwrap();
        assert_eq!(g["4"]["class_type"], "LoadImage");
        assert_eq!(g["11"]["inputs"]["pixels"], json!(["4", 0]));
        assert_eq!(g["8"]["inputs"]["samples"], json!(["11", 0]));
        assert_eq!(g["9"]["inputs"]["denoise"], 1.0);
        assert_eq!(g["13"]["inputs"]["model"], json!(["1", 0]));
        assert_eq!(g["9"]["inputs"]["model"], json!(["13", 0]));
        assert_eq!(g["5"]["inputs"]["image"], "ref.png");
    }
}
