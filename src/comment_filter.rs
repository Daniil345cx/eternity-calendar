// SPDX-License-Identifier: AGPL-3.0-only

pub(super) const MAX_COMMENT_BYTES: usize = 640 * 1024;
pub(super) const LOW_ENTROPY_ERROR: &str = "Извините, фильтры вечности посчитали данный комментарий спамом, т.к. у него крайне низкая энтропия";

const MIN_COMPRESSION_BYTES: usize = 3000;
const MAX_COMPRESSION_RATIO: usize = 15;

pub(super) fn is_low_entropy(message: &str) -> bool {
    let original_size = message.len();
    if original_size <= MIN_COMPRESSION_BYTES {
        return false;
    }
    zstd::bulk::compress(message.as_bytes(), 0).is_ok_and(|compressed| {
        compressed.len().saturating_mul(MAX_COMPRESSION_RATIO) < original_size
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_highly_repetitive_long_text() {
        assert!(is_low_entropy(&"a".repeat(MIN_COMPRESSION_BYTES + 1)));
    }

    #[test]
    fn accepts_short_or_varied_text() {
        assert!(!is_low_entropy(&"a".repeat(MIN_COMPRESSION_BYTES)));
        let varied = (0..4000).map(|n| format!("{n:04x}")).collect::<String>();
        assert!(!is_low_entropy(&varied));
    }

    #[test]
    fn respects_comment_byte_limit() {
        assert_eq!(MAX_COMMENT_BYTES, 640 * 1024);
    }
}
