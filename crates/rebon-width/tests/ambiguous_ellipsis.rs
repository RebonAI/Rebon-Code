use rebon_width::{set_ambiguous_wide, str_width, truncate_to_ellipsis};

// 单独的测试进程避免全局宽度设置干扰默认窄宽度下的其他用例。
#[test]
fn ellipsis_reserves_its_actual_width_in_cjk_terminals() {
    set_ambiguous_wide(true);
    assert_eq!(str_width("…"), 2);
    assert_eq!(truncate_to_ellipsis("你好世界", 1), ".");
    assert_eq!(truncate_to_ellipsis("你好世界", 2), "…");
    assert_eq!(truncate_to_ellipsis("你好世界", 5), "你…");
    for width in 0..=16 {
        let clipped = truncate_to_ellipsis("a👩🏽‍💻中文·e\u{301}—更多", width);
        assert!(str_width(&clipped) <= width, "{clipped:?}, width = {width}");
    }
}
