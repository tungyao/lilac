//! 应用资源源：在 gpui-kit 默认组件图标（107 个）基础上，仅额外内嵌 Lilac 实际用到的
//! Lucide 图标，避免引入完整图标库带来的体积增长。

use gpui_kit::assets::__private as icons;
use gpui_kit::{AssetSource, SharedString};
use std::borrow::Cow;

/// 额外内嵌的 Lucide 图标：`(资源路径, SVG 字节)`。
const EXTRA_ICONS: &[(&str, &[u8])] = &[
    icons::Activity,
    icons::ArchiveRestore,
    icons::ArrowDownUp,
    icons::Clock,
    icons::Database,
    icons::DatabaseBackup,
    icons::FileClock,
    icons::Eraser,
    icons::FileArchive,
    icons::FileCode,
    icons::FileKey,
    icons::FingerprintPattern,
    icons::Flower2,
    icons::FolderPlus,
    icons::FolderSync,
    icons::House,
    icons::Import,
    icons::KeyRound,
    icons::Languages,
    icons::Link,
    icons::Link2,
    icons::ListChecks,
    icons::Lock,
    icons::LockKeyhole,
    icons::LockOpen,
    icons::LogIn,
    icons::Monitor,
    icons::Pencil,
    icons::Plug,
    icons::RotateCcw,
    icons::Server,
    icons::Shield,
    icons::ShieldAlert,
    icons::ShieldCheck,
    icons::ShieldQuestionMark,
    icons::Sparkles,
    icons::Terminal,
    icons::Trash,
    icons::Type,
    icons::Unplug,
    icons::Upload,
    icons::Waypoints,
    icons::WifiOff,
    icons::X,
    icons::Zap,
];

/// Lilac 应用资源源。
pub struct LilacAssets;

impl AssetSource for LilacAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, data)) = EXTRA_ICONS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*data)));
        }
        gpui_kit::assets::Assets::get(path)
            .map(|file| Some(file.data))
            .ok_or_else(|| anyhow::anyhow!("could not find asset at path \"{path}\""))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut names: Vec<SharedString> = gpui_kit::assets::Assets::iter()
            .filter(|name| name.starts_with(path))
            .map(Into::into)
            .collect();
        for (p, _) in EXTRA_ICONS {
            if p.starts_with(path) {
                names.push((*p).into());
            }
        }
        Ok(names)
    }
}
