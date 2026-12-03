//! 品牌美术资产：logo、背景、功能图标。
//!
//! # 为什么要 `include_bytes!` 而不是运行时读文件
//!
//! 发布包是一个 zip，用户解压后双击 exe。如果这里用 `std::fs::read`，
//! 就得保证 assets/ 目录跟 exe 一起被拷过去、且工作目录正确 —— 两者都会出问题：
//! 用户从桌面快捷方式启动时 cwd 不是 exe 所在目录。
//!
//! 编译期嵌进二进制，**资源就在 exe 里**，没有路径问题，也少一类"图裂了"的报告。
//! 代价是 exe 大几 MB —— 换来的确定性值得。
//!
//! # 图片来源
//!
//! `assets/brand/` 下这几张为月光主题原生视觉资产（浅蓝到紫的渐变、蝴蝶、玻璃质感、月光）。

use std::sync::OnceLock;

/// 一张已解码、等待上传到 GPU 的图。
pub struct BrandImage {
    pub rgba: Vec<u8>,
    pub width: usize,
    pub height: usize,
}

/// 解析一张 PNG/WebP。解析失败返回 None —— 品牌图裂了不该让整个界面崩。
fn decode(bytes: &[u8]) -> Option<BrandImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(BrandImage {
        rgba: img.into_raw(),
        width: width as usize,
        height: height as usize,
    })
}

macro_rules! lazy_image {
    ($name:ident, $loader:ident, $path:literal) => {
        static $loader: OnceLock<Option<BrandImage>> = OnceLock::new();

        /// 懒加载：第一次真正画到界面上时才解码，避免启动时白花几十毫秒。
        pub fn $name() -> Option<&'static BrandImage> {
            $loader
                .get_or_init(|| decode(include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/", $path))))
                .as_ref()
        }
    };
}

// ★ 顶栏那个位子是 22px。
//
//   原来嵌的是 assets/brand/logo.png（水晶蝴蝶+画笔，细节很足）——
//   那张图放大看很漂亮，但缩到 22px 之后细节全糊成一团紫疙瘩，
//   认不出是蝴蝶也认不出是画笔。实测截图确认过。
//
//   所以另做了一张 logo-mark-2.png：两片翅膀交叉成 X、纯渐变填充、无内部线条。
//   它在大尺寸下不如前者"精致"，但在 22px 下是个干净的标记 ——
//   **图标该按它最终被看到的尺寸来选，不是按预览尺寸。**
//
//   原来那张 logo.png 保留在仓库里，将来做关于页/启动画面的大图时用得上。
lazy_image!(logo, LOGO, "../../assets/brand/logo-mark-2.png");
lazy_image!(hero, HERO, "../../assets/brand/bg-hero-v2.webp");
lazy_image!(moon_hero, MOON_HERO, "../../assets/brand/moon-hero.jpg");
lazy_image!(moon_avatar, MOON_AVATAR, "../../assets/brand/moon-avatar.png");
lazy_image!(moon_empty, MOON_EMPTY, "../../assets/brand/moon-empty.png");
lazy_image!(icon_gallery, ICON_GALLERY, "../../assets/brand/icon-gallery.png");
lazy_image!(icon_cloud, ICON_CLOUD, "../../assets/brand/icon-cloud.png");
lazy_image!(icon_prompt, ICON_PROMPT, "../../assets/brand/icon-prompt.png");
lazy_image!(icon_comfy, ICON_COMFY, "../../assets/brand/icon-comfy.png");
lazy_image!(icon_video, ICON_VIDEO, "../../assets/brand/icon-video.png");

#[cfg(test)]
mod tests {
    use super::*;

    /// 每张图都要真的能解出来。
    ///
    /// 这条测试的价值在于：`include_bytes!` 在编译期就检查了文件存在，
    /// 但**不检查它是不是合法的图**。换图时拷错文件、拷成 0 字节，
    /// 编译照样通过，运行时才裂 —— 那时已经进发布包了。
    #[test]
    fn every_brand_image_decodes() {
        let cases: [(&str, Option<&BrandImage>); 10] = [
            ("logo", logo()),
            ("hero", hero()),
            ("moon_hero", moon_hero()),
            ("moon_avatar", moon_avatar()),
            ("moon_empty", moon_empty()),
            ("icon_gallery", icon_gallery()),
            ("icon_cloud", icon_cloud()),
            ("icon_prompt", icon_prompt()),
            ("icon_comfy", icon_comfy()),
            ("icon_video", icon_video()),
        ];
        for (name, image) in cases {
            let image = image.unwrap_or_else(|| panic!("{name} 解不出来"));
            assert!(image.width > 0 && image.height > 0, "{name} 尺寸为零");
            assert_eq!(
                image.rgba.len(),
                image.width * image.height * 4,
                "{name} 的 RGBA 长度与尺寸对不上"
            );
        }
    }

    /// 背景图必须是横的。
    ///
    /// 它是拿去铺在首页 banner 上的，竖图会被拉得很难看。
    /// 这条用断言把"选图时该看比例"这件事钉住。
    #[test]
    fn hero_is_landscape() {
        let hero = hero().expect("hero 解不出来");
        assert!(
            hero.width > hero.height,
            "首页背景应当是横图，实际 {}x{}",
            hero.width,
            hero.height
        );
    }
}
