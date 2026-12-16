use super::super::NoptList;

pub(super) const _AUTH: NoptList = NoptList {
    boolean: false,
    string: true,
    number: false,
    null: true,
    literals: &[],
};

pub(super) const ACCESS: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["public", "restricted"],
};

pub(super) const ACCESS_2: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["private", "public", "restricted"],
};

pub(super) const ALLOW_DIRECTORY: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["all", "none", "root"],
};

pub(super) const ALLOW_SCRIPTS: NoptList = NoptList {
    boolean: false,
    string: true,
    number: false,
    null: false,
    literals: &[],
};

pub(super) const ALSO: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["dev", "development"],
};

pub(super) const AUDIT_LEVEL: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["critical", "high", "info", "low", "moderate", "none"],
};

pub(super) const AUTH_TYPE: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["legacy", "web"],
};

pub(super) const BEFORE: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &[],
};

pub(super) const BROWSER: NoptList = NoptList {
    boolean: true,
    string: true,
    number: false,
    null: true,
    literals: &[],
};

pub(super) const COLOR: NoptList = NoptList {
    boolean: true,
    string: false,
    number: false,
    null: false,
    literals: &["always"],
};

pub(super) const DEPTH: NoptList = NoptList {
    boolean: false,
    string: false,
    number: true,
    null: true,
    literals: &[],
};

pub(super) const EXPECT_RESULTS: NoptList = NoptList {
    boolean: true,
    string: false,
    number: false,
    null: true,
    literals: &[],
};

pub(super) const INCLUDE: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["dev", "optional", "peer", "prod"],
};

pub(super) const INIT_AUTHOR_URL: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &[""],
};

pub(super) const INSTALL_STRATEGY: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["hoisted", "linked", "nested", "shallow"],
};

pub(super) const LOCATION: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["global", "project", "user"],
};

pub(super) const LOCKFILE_VERSION: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["1", "2", "3"],
};

pub(super) const LOGLEVEL: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &[
        "error", "http", "info", "notice", "silent", "silly", "verbose", "warn",
    ],
};

pub(super) const OMIT: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["dev", "optional", "peer"],
};

pub(super) const ONLY: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["prod", "production"],
};

pub(super) const ORGS_PERMISSION: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &["no-access", "read-only", "read-write"],
};

pub(super) const PACKAGES_AND_SCOPES_PERMISSION: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: true,
    literals: &[
        "no-access",
        "read-only",
        "read-write",
        "read-write-stage-only",
    ],
};

pub(super) const REPLACE_REGISTRY_HOST: NoptList = NoptList {
    boolean: false,
    string: true,
    number: false,
    null: false,
    literals: &["always", "never", "npmjs"],
};

pub(super) const SBOM_FORMAT: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["cyclonedx", "spdx"],
};

pub(super) const SBOM_TYPE: NoptList = NoptList {
    boolean: false,
    string: false,
    number: false,
    null: false,
    literals: &["application", "framework", "library"],
};
