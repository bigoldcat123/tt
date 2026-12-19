pub fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    format!("{}… [截断]", &text[..text.floor_char_boundary(limit)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_respects_utf8_boundaries() {
        assert_eq!(clip("a中", 4), "a中");
        assert_eq!(clip("a中", 3), "a… [截断]");
    }
}
