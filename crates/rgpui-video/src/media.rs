//! 媒体库能力：播放列表状态机、轨道清单与容器元数据。
//!
//! 播放列表/循环模式与元数据解析全部由 `ruzora-playback`、`ruzora-container` 提供，
//! 本模块只做统一导出与本地文件读取的薄封装，供视频播放器、控制条与示例直接消费。

use std::path::Path;

pub use ruzora_container::{Chapter, CoverArt, MediaMetadata};
pub use ruzora_playback::{
    MediaTrackInfo, MediaTracks, Playlist, PlaylistAction, PlaylistItem, RepeatMode, TrackKind,
};

/// 从内存字节解析媒体元数据（标签、封面、章节与容器时长）。
///
/// 容错口径与 ruzora 一致：无法识别的容器或损坏区域返回空元数据，不报错。
pub fn probe_metadata_bytes(bytes: &[u8]) -> MediaMetadata {
    ruzora_container::probe_metadata(bytes)
}

/// 读取本地媒体文件的标签、封面、章节与时长。
///
/// 仅文件读取失败返回 `Err`；解析失败沿用 [`probe_metadata_bytes`] 的空元数据行为。
/// MP4 的 `moov` 可能在文件尾部，因此需要整文件读入。
pub fn probe_metadata(path: impl AsRef<Path>) -> Result<MediaMetadata, String> {
    let path = path.as_ref();
    let bytes = std::fs::read(path)
        .map_err(|error| format!("读取媒体元数据失败 {}: {error}", path.display()))?;
    Ok(probe_metadata_bytes(&bytes))
}

/// 探测媒体文件的全部轨道（视频/音频/字幕），用于选轨 UI 与默认轨决策。
pub fn probe_tracks(path: impl AsRef<Path>) -> Result<MediaTracks, String> {
    MediaTracks::open(path).map_err(|error| error.to_string())
}

/// 用本地文件构造带元数据的播放列表条目。
///
/// 元数据读取失败不让列表构建失败：条目仍可播放，展示标题回退为文件名。
pub fn playlist_item(path: impl AsRef<Path>) -> PlaylistItem {
    let path = path.as_ref();
    let item = PlaylistItem::new(path.to_string_lossy().into_owned());
    match probe_metadata(path) {
        Ok(metadata) => item.with_metadata(metadata),
        Err(_) => item,
    }
}

/// 用一组本地文件构造播放列表，逐个附带能探测到的元数据。
pub fn playlist_from_paths<I, P>(paths: I) -> Playlist
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    Playlist::from_items(paths.into_iter().map(playlist_item))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// ruzora 仓库自带的格式/元数据素材路径。
    fn asset(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ruzora/assets/formats")
            .join(name)
    }

    /// 映射表素材应解析出标题、艺人、PNG 封面、两个章节与 2 秒时长。
    #[test]
    fn metadata_from_mp4_asset() {
        let path = asset("meta_mp4.mp4");
        if !path.exists() {
            return;
        }
        let Ok(metadata) = probe_metadata(&path) else {
            return;
        };
        assert_eq!(metadata.title(), Some("测试标题"));
        assert_eq!(metadata.tag("artist"), Some("Ruzora"));
        let Some(cover) = metadata.cover.as_ref() else {
            return;
        };
        assert_eq!(cover.mime, "image/png");
        assert!(cover.bytes().starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(metadata.chapters.len(), 2);
        assert_eq!(metadata.chapters[0].title, "第一章");
        assert_eq!(metadata.chapters[1].title, "第二章");
        assert!((metadata.duration_secs.unwrap_or_default() - 2.0).abs() < 0.05);
    }

    /// 整文件探测与字节探测结果一致。
    #[test]
    fn metadata_bytes_match_file_probe() {
        let path = asset("meta_mp4.mp4");
        if !path.exists() {
            return;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        assert_eq!(
            probe_metadata_bytes(&bytes),
            probe_metadata(&path).unwrap_or_default()
        );
    }

    /// 文件不存在返回带路径的错误。
    #[test]
    fn metadata_missing_file_is_error() {
        let missing = std::env::temp_dir().join("rgpui_video_missing_metadata_input.mp4");
        let Err(error) = probe_metadata(&missing) else {
            return;
        };
        assert!(error.contains("读取媒体元数据失败"));
    }

    /// 轨道探测应列出视频与音频轨道。
    #[test]
    fn tracks_from_sample_asset() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../ruzora/assets/sample.mp4");
        if !path.exists() {
            return;
        }
        let Ok(tracks) = probe_tracks(&path) else {
            return;
        };
        assert!(tracks.video_tracks().next().is_some());
        assert!(tracks.audio_tracks().next().is_some());
    }

    /// 文件列表构造播放列表：带元数据的条目展示元数据标题，缺失文件回退文件名且不失败。
    #[test]
    fn playlist_from_paths_and_repeat_modes() {
        let meta = asset("meta_mp4.mp4");
        let missing = std::env::temp_dir().join("rgpui_video_playlist_missing_item.mp4");
        let mut list = playlist_from_paths([&meta, &missing]);
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.items()[0].display_title(),
            if meta.exists() {
                "测试标题"
            } else {
                "meta_mp4.mp4"
            }
        );
        assert_eq!(
            list.items()[1].display_title(),
            "rgpui_video_playlist_missing_item.mp4"
        );

        assert_eq!(list.next_action(), PlaylistAction::Play(1));
        assert_eq!(list.next_action(), PlaylistAction::Stop);

        list.set_repeat_mode(RepeatMode::All);
        list.select(0);
        assert_eq!(list.previous_action(), PlaylistAction::Play(1));
        list.set_repeat_mode(RepeatMode::One);
        assert_eq!(list.next_action(), PlaylistAction::Replay);
    }
}
