//! The GitHub repositories this tree publishes to and takes from. A fork changes `REPO` and nothing else here;
//! the Android app has the same constant in `OneiosReleases.REPO` (app/app-android/core/model).

/// Where this tree's releases (runtime, APK, SAPD kit) are published and looked up first.
pub const REPO: &str = "tsryzenstech/OneiOS";
/// The project this tree is a fork of: the pinned kernels' releases, and the SAPD kit while `REPO` has none.
pub const UPSTREAM: &str = "akshaynexus/OneiOS";

/// The GitHub account of `REPO`.
pub fn owner() -> &'static str {
    REPO.split_once('/').map_or(REPO, |(owner, _)| owner)
}

/// True when a git remote's address (https or ssh, with or without `.git`) is `repo` on github.com.
pub fn is_remote_of(url: &str, repo: &str) -> bool {
    let url = url.trim().trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    ["https://github.com/", "ssh://git@github.com/", "git@github.com:"]
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))
        .is_some_and(|path| path.eq_ignore_ascii_case(repo))
}

/// The last of upstream's releases this fork's history contains. Its tags up to here are not all in the fork.
const LAST_UPSTREAM: (u32, u32, u32) = (0, 1, 129);

/// The left side of a GitHub comparison with an earlier release: upstream's own tag for a release from before the fork's
/// first one, this repository's tag for every later one.
pub fn compare_base(tag: &str) -> String {
    let mut parts = tag.trim_start_matches('v').splitn(3, '.').map(|p| p.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten(), parts.next().flatten()) {
        (Some(a), Some(b), Some(c)) if (a, b, c) <= LAST_UPSTREAM => {
            format!("{}:{tag}", UPSTREAM.split_once('/').map_or(UPSTREAM, |(owner, _)| owner))
        }
        _ => tag.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_matches_only_its_own_repository() {
        for url in [
            "https://github.com/a/B",
            "https://github.com/a/B.git",
            "git@github.com:a/b.git",
            "ssh://git@github.com/a/B/",
        ] {
            assert!(is_remote_of(url, "a/B"), "{url}");
        }
        for url in ["https://github.com/c/B", "https://example.com/a/B", "https://github.com/a/B2", "a/B"] {
            assert!(!is_remote_of(url, "a/B"), "{url}");
        }
        assert_eq!(format!("{}/OneiOS", owner()), REPO);
    }
}
