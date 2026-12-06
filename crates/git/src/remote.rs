//! Remote URLs as repository identity.

/// Reduces a remote URL to a lowercased `host/path`, so that every way of cloning a
/// repository names it the same. `None` for local paths and anything without a host.
pub fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if !matches!(
                scheme.as_str(),
                "http" | "https" | "ssh" | "git" | "git+ssh" | "ssh+git"
            ) {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            (without_port(without_user(authority)), path)
        }
        None => split_scp(url)?,
    };
    let path = path.trim_matches('/').to_lowercase();
    let path = path
        .strip_suffix(".git")
        .unwrap_or(&path)
        .trim_end_matches('/');
    let host = authority.to_lowercase();
    if host.is_empty() || path.is_empty() || host.contains(['\\', ' ']) {
        return None;
    }
    Some(format!("{host}/{path}"))
}

/// Splits git's `[user@]host:path` form into host and path.
fn split_scp(url: &str) -> Option<(&str, &str)> {
    // A bracketed IPv6 address has colons of its own.
    let host_end = match url.find('[') {
        Some(open) if !url[..open].contains(['/', ':']) => open + url[open..].find(']')?,
        _ => 0,
    };
    let colon = host_end + url[host_end..].find(':')?;
    let (authority, path) = (&url[..colon], &url[colon + 1..]);
    let host = without_user(authority);
    // A slash first means a local path; one letter is a Windows drive; `::` names a
    // remote helper.
    if authority.contains(['/', '\\']) || host.len() < 2 || path.starts_with(':') {
        return None;
    }
    Some((host, path))
}

fn without_user(authority: &str) -> &str {
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

fn without_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_clone_form_names_the_same_repository() {
        for url in [
            "git@github.com:Huijiro/mcp-docs.git",
            "git@github.com:Huijiro/mcp-docs",
            "github.com:Huijiro/mcp-docs.git",
            "git@github.com:/Huijiro/mcp-docs.git",
            "https://github.com/Huijiro/mcp-docs",
            "https://github.com/Huijiro/mcp-docs.git",
            "https://github.com/Huijiro/mcp-docs/",
            "https://GitHub.com:443/Huijiro/MCP-Docs.GIT",
            "https://oauth2:THISISAVERYOBVIOUSTESTTOKEN@github.com/Huijiro/mcp-docs.git",
            "http://github.com/Huijiro/mcp-docs",
            "ssh://git@github.com/Huijiro/mcp-docs.git",
            "ssh://git@github.com:22/Huijiro/mcp-docs.git",
            "git+ssh://git@github.com/Huijiro/mcp-docs.git",
            "git://github.com/Huijiro/mcp-docs.git",
            "  https://github.com/Huijiro/mcp-docs.git\n",
        ] {
            assert_eq!(
                normalize_remote(url).as_deref(),
                Some("github.com/huijiro/mcp-docs"),
                "{url:?}"
            );
        }
    }

    #[test]
    fn other_hosts_and_paths() {
        for (url, expected) in [
            ("https://user@host/a/b.git/", "host/a/b"),
            ("https://us@er:pa@ss@host/a/b", "host/a/b"),
            (
                "https://gitlab.com/group/sub/repo.git",
                "gitlab.com/group/sub/repo",
            ),
            (
                "git@ssh.dev.azure.com:v3/org/project/repo",
                "ssh.dev.azure.com/v3/org/project/repo",
            ),
            ("work-alias:team/repo.git", "work-alias/team/repo"),
            ("ssh://git@[2001:db8::1]:2222/a/b.git", "[2001:db8::1]/a/b"),
            ("git@[2001:db8::1]:a/b.git", "[2001:db8::1]/a/b"),
            ("https://host/a/b.github.io", "host/a/b.github.io"),
        ] {
            assert_eq!(normalize_remote(url).as_deref(), Some(expected), "{url:?}");
        }
    }

    #[test]
    fn local_paths_and_hostless_urls_are_none() {
        for url in [
            "",
            "/srv/git/repo.git",
            "./repo",
            "../repo.git",
            "~/code/repo",
            "repo",
            "dir/repo",
            "./odd:name",
            "dir/odd:name",
            "file:///srv/git/repo.git",
            "file://host/srv/repo.git",
            r"C:\code\repo",
            "C:/code/repo",
            r"\\server\share\repo",
            "https://github.com",
            "https://github.com/",
            "https:///a/b",
            "git@github.com:",
            ":a/b",
            "codecommit::us-east-1://repo",
            "ftp://host/a/b",
        ] {
            assert_eq!(normalize_remote(url), None, "{url:?}");
        }
    }
}
