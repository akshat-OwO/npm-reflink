use super::*;

pub(crate) fn url_npm_saves(resolved: &str, npm_major: Option<u32>) -> Option<String> {
    let npm_major = npm_major?;
    let GitRepository::Hosted {
        host,
        user,
        project,
    } = git_repository(resolved)
    else {
        return None;
    };
    let (url, committish) = resolved.split_once('#')?;
    let (scheme, rest) = url.split_once("://")?;
    if committish.contains('%') {
        return None;
    }
    let (userinfo, ..) = authority_parts(rest);
    let login = userinfo.strip_suffix(':').unwrap_or(userinfo);
    let has_login = scheme != "git+ssh" && !login.is_empty();
    if has_login && !is_plain_login(login) {
        return None;
    }
    let origin = if has_login && host != GIST_HOST {
        format!("git+https://{login}@{host}")
    } else if has_login || (npm_major >= 12 && scheme == "git+https") {
        format!("git+https://{host}")
    } else {
        format!("git+ssh://git@{host}")
    };
    let owner = if user.is_empty() { "" } else { "/" };
    Some(format!("{origin}{owner}{user}/{project}.git#{committish}"))
}

fn is_plain_login(login: &str) -> bool {
    !login.starts_with(':')
        && login.matches(':').count() <= 1
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~:".contains(&b))
}

impl Lockfile<'_> {
    pub(crate) fn read_git_urls_as_npm(&mut self, npm_major: Option<u32>) -> bool {
        let mut rewritten = false;
        for entry in self.packages.iter_mut().flat_map(BTreeMap::values_mut) {
            if let Some(saved) = entry.git_url_npm_rewrites(npm_major) {
                entry.resolved = Some(Cow::Owned(saved));
                rewritten = true;
            }
        }
        rewritten
    }
}

impl LockfilePackage<'_> {
    pub(crate) fn git_url_npm_rewrites(&self, npm_major: Option<u32>) -> Option<String> {
        let resolved = self
            .resolved
            .as_deref()
            .filter(|url| is_git_resolved(url))?;
        url_npm_saves(resolved, npm_major).filter(|saved| !self.link && saved != resolved)
    }
}
