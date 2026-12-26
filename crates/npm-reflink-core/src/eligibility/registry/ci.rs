use std::collections::BTreeMap;

use Sign::{Contains, Is, Set, SetToAny};

use super::ParsedHttpUrl;
use crate::npm_semver::Version;

enum Sign {
    Set(&'static [&'static str]),
    SetToAny(&'static [&'static str]),
    Is(&'static str, &'static str),
    Contains(&'static str, &'static str),
}

const GITHUB_ACTIONS: &str = "GITHUB_ACTIONS";

const SERVICES: [(&str, Sign); 53] = [
    ("agola-ci", Set(&["AGOLA_GIT_REF"])),
    ("alpic", Set(&["ALPIC_HOST"])),
    ("appcircle", Set(&["AC_APPCIRCLE"])),
    ("appveyor", Set(&["APPVEYOR"])),
    ("aws-codebuild", Set(&["CODEBUILD_BUILD_ARN"])),
    ("azure-pipelines", Set(&["TF_BUILD"])),
    ("bamboo", Set(&["bamboo_planKey"])),
    ("bitbucket-pipelines", Set(&["BITBUCKET_COMMIT"])),
    ("bitrise", Set(&["BITRISE_IO"])),
    ("buddy", Set(&["BUDDY_WORKSPACE_ID"])),
    ("buildkite", Set(&["BUILDKITE"])),
    ("circleci", Set(&["CIRCLECI"])),
    ("cirrus-ci", Set(&["CIRRUS_CI"])),
    ("cloudflare-pages", Set(&["CF_PAGES"])),
    ("cloudflare-workers", Set(&["WORKERS_CI"])),
    ("codefresh", Set(&["CF_BUILD_ID"])),
    ("codemagic", Set(&["CM_BUILD_ID"])),
    ("codeship", Is("CI_NAME", "codeship")),
    ("drone", Set(&["DRONE"])),
    ("dsari", Set(&["DSARI"])),
    ("earthly", Set(&["EARTHLY_CI"])),
    ("expo-application-services", Set(&["EAS_BUILD"])),
    ("gerrit", Set(&["GERRIT_PROJECT"])),
    ("gitea-actions", Set(&["GITEA_ACTIONS"])),
    ("github-actions", Set(&[GITHUB_ACTIONS])),
    ("gitlab-ci", Set(&["GITLAB_CI"])),
    ("gocd", Set(&["GO_PIPELINE_LABEL"])),
    ("google-cloud-build", Set(&["BUILDER_OUTPUT"])),
    ("harness-ci", Set(&["HARNESS_BUILD_ID"])),
    ("heroku", Contains("NODE", "/app/.heroku/node/bin/node")),
    ("hudson", Set(&["HUDSON_URL"])),
    ("jenkins", Set(&["JENKINS_URL", "BUILD_ID"])),
    ("layerci", Set(&["LAYERCI"])),
    ("magnum-ci", Set(&["MAGNUM"])),
    ("netlify-ci", Set(&["NETLIFY"])),
    ("nevercode", Set(&["NEVERCODE"])),
    ("prow", Set(&["PROW_JOB_ID"])),
    ("releasehub", Set(&["RELEASE_BUILD_ID"])),
    ("render", Set(&["RENDER"])),
    ("sail-ci", Set(&["SAILCI"])),
    ("screwdriver", Set(&["SCREWDRIVER"])),
    ("semaphore", Set(&["SEMAPHORE"])),
    ("sourcehut", Is("CI_NAME", "sourcehut")),
    ("strider-cd", Set(&["STRIDER"])),
    ("taskcluster", Set(&["TASK_ID", "RUN_ID"])),
    ("teamcity", Set(&["TEAMCITY_VERSION"])),
    ("travis-ci", Set(&["TRAVIS"])),
    ("vela", Set(&["VELA"])),
    ("vercel", SetToAny(&["NOW_BUILDER", "VERCEL"])),
    ("visual-studio-app-center", Set(&["APPCENTER_BUILD_ID"])),
    ("woodpecker", Is("CI", "woodpecker")),
    ("xcode-cloud", Set(&["CI_XCODE_PROJECT"])),
    ("xcode-server", Set(&["XCS"])),
];

pub(super) fn user_agent_token(
    npm: &Version,
    env: &BTreeMap<String, String>,
) -> Result<String, String> {
    let value = |name: &str| env.get(name).map_or("", String::as_str);
    let is_set = |name: &&str| !value(name).is_empty();
    if value("CI") == "false" {
        return Ok(String::new());
    }
    let shows = |sign: &Sign| match sign {
        Set(names) => names.iter().all(is_set),
        SetToAny(names) => names.iter().any(is_set),
        Is(name, wanted) => value(name) == *wanted,
        Contains(name, part) => value(name).contains(part),
    };
    let service = SERVICES
        .iter()
        .rev()
        .find(|(service, sign)| shows(sign) && knows_service(npm, service));
    let Some((service, _)) = service else {
        return Ok(String::new());
    };
    let place = if is_set(&GITHUB_ACTIONS) && names_github_place(npm) {
        github_place(
            value("GITHUB_SERVER_URL").trim(),
            value("RUNNER_ENVIRONMENT").trim(),
        )?
    } else {
        None
    };
    Ok(place.map_or_else(
        || format!("ci/{service}"),
        |place| format!("ci/{service}/{place}"),
    ))
}

fn names_github_place(npm: &Version) -> bool {
    npm.numbers() >= (11, 17, 0)
}

fn knows_service(npm: &Version, service: &str) -> bool {
    let (since_in_npm_10, since_in_npm_11) = match service {
        "cloudflare-pages" => ((10, 9, 3), (11, 3, 0)),
        "cloudflare-workers" => ((10, 9, 5), (11, 5, 0)),
        "alpic" => ((10, 9, 5), (11, 9, 0)),
        _ => return true,
    };
    let npm = npm.numbers();
    npm >= since_in_npm_11 || (npm.0 == 10 && npm >= since_in_npm_10)
}

fn github_place(server: &str, runner: &str) -> Result<Option<&'static str>, String> {
    if !server.contains("://") {
        return Ok(None);
    }
    let host = ParsedHttpUrl::parse(server)
        .map(|url| url.host)
        .ok_or_else(|| "GITHUB_SERVER_URL is not a plain URL".to_owned())?;
    Ok(Some(match (host.as_str(), runner) {
        ("github.com", "github-hosted") => "dotcom-hosted",
        ("github.com", "self-hosted") => "dotcom-selfhosted",
        ("github.com", _) => "dotcom",
        (host, _) if host == "ghe.com" || host.ends_with(".ghe.com") => "ghecom",
        _ => "ghes",
    }))
}
