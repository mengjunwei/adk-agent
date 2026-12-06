//! 信封渲染：CHANNEL_POST 通知文本（preview 超 1024B 头尾保留 + read_post 提示，
//! cortex mod.rs:278-294 同款）。
pub const ENVELOPE_PREVIEW_MAX_BYTES: usize = 1024;

/// 频道帖信封：`[board/{channel}] {author} posted a new message: {preview}` 形态。
pub fn render_channel_post_envelope(channel: &str, author: &str, preview: &str) -> String {
    format!(
        "[board/{channel}] {author} posted a new message: {}",
        clip_preview(preview)
    )
}

/// 线程回复信封。
pub fn render_thread_reply_envelope(root: &str, author: &str, preview: &str) -> String {
    format!(
        "[thread {root}] {author} replied: {}",
        clip_preview(preview)
    )
}

/// 超长 preview 头尾保留（1KB 预算，中间以省略标记衔接）。
pub fn clip_preview(preview: &str) -> String {
    let budget = ENVELOPE_PREVIEW_MAX_BYTES;
    if preview.len() <= budget {
        return preview.to_string();
    }
    let head = budget * 2 / 3;
    let tail = budget - head;
    let mut cut = head;
    while !preview.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut end = preview.len() - tail;
    while !preview.is_char_boundary(end) {
        end += 1;
    }
    format!(
        "{}\n[...truncated. Use read_post for the rest.]\n{}",
        &preview[..cut],
        &preview[end..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_envelope_format() {
        let e = render_channel_post_envelope("general", "sess-1", "hello");
        assert!(e.contains("[board/general]"));
        assert!(e.contains("hello"));
    }

    #[test]
    fn clip_keeps_short_preview() {
        assert_eq!(clip_preview("short"), "short");
    }

    #[test]
    fn clip_trims_long_with_marker() {
        let long = "字".repeat(5_000);
        let clipped = clip_preview(&long);
        assert!(clipped.len() < long.len());
        assert!(clipped.contains("read_post"));
        // UTF-8 边界安全（不 panic 即验证）
        assert!(clipped.starts_with("字"));
    }
}
