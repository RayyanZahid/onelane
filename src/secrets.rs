//! A small credential check for the lines a land adds. It matches token shapes, so it
//! catches the common keys and misses anything unusual. Add your own scanner as a gate
//! command when you need more.

pub fn find(line: &str) -> Option<&'static str> {
    if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
        return Some("a private key");
    }
    for w in line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        let n = w.len();
        if n == 20 && w.starts_with("AKIA") && w.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            return Some("an AWS access key");
        }
        if n >= 40 && ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"].iter().any(|p| w.starts_with(p)) {
            return Some("a GitHub token");
        }
        if n >= 50 && w.starts_with("github_pat_") {
            return Some("a GitHub token");
        }
        if n >= 40 && w.starts_with("sk-ant-") {
            return Some("an Anthropic API key");
        }
        if n >= 40 && w.starts_with("sk-") {
            return Some("an API secret key");
        }
        if n >= 30 && ["xoxb-", "xoxp-", "xoxa-"].iter().any(|p| w.starts_with(p)) {
            return Some("a Slack token");
        }
        if n == 39 && w.starts_with("AIza") {
            return Some("a Google API key");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn finds_token_shapes() {
        let aws = format!("key = \"{}{}\"", "AKIA", "ABCDEFGHIJKLMNOP");
        assert_eq!(find(&aws), Some("an AWS access key"));
        let gh = format!("token: {}{}", "ghp_", "a".repeat(36));
        assert_eq!(find(&gh), Some("a GitHub token"));
        let pem = format!("{} RSA {}", "-----BEGIN", "PRIVATE KEY-----");
        assert_eq!(find(&pem), Some("a private key"));
    }

    #[test]
    fn leaves_plain_code_alone() {
        assert_eq!(find("let sk = compute(skill - 3);"), None);
        assert_eq!(find("AKIA is the prefix of an AWS key id"), None);
        assert_eq!(find("https://example.com/a/very/long/path/that/keeps/going/and/going"), None);
    }
}
