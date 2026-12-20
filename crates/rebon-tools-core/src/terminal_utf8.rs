//! PTY 读取边界与 VT 解析器之间的 UTF-8 分包处理。

/// 顺序提交给 VT 解析器的非空切片。每次读取或主动分块后都应调用一次。
///
/// vte 0.15 补全上个分包末尾的多字节字符时，可能预读到下一个字符。
/// 例如先收到 CC，再收到 81 20 F0 时，解析器会吞掉中间的 ASCII 空格。
/// 先单独提交最多三个续字节，保留控制序列和非法字节供 VT 解析器自行处理。
pub fn vt_chunks(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let continuation = bytes
        .iter()
        .take(3)
        .take_while(|&&b| b & 0xc0 == 0x80)
        .count();
    let (tail, rest) = bytes.split_at(continuation);
    [tail, rest].into_iter().filter(|piece| !piece.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolates_continuations_without_copying_or_dropping_input() {
        let packet = b"\x81 \xf0\x9f\x99\x82";
        let mut pieces = vt_chunks(packet);
        assert_eq!(pieces.next(), Some(&packet[..1]));
        assert_eq!(pieces.next(), Some(&packet[1..]));
        assert_eq!(pieces.next(), None);

        for bytes in [
            b"".as_slice(),
            b"\x80\x80\x80\x80\x1b[0m",
            b"\x82",
            "中文 e\u{301} 🙂\x1b[2K".as_bytes(),
        ] {
            for split in 0..=bytes.len() {
                let chunks = vt_chunks(&bytes[..split]).chain(vt_chunks(&bytes[split..]));
                let joined = chunks
                    .inspect(|chunk| assert!(!chunk.is_empty()))
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>();
                assert_eq!(joined, bytes);
            }
        }
    }
}
