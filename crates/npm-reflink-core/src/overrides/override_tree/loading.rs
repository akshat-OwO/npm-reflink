use super::*;

enum LoadingSpec {
    Range(Option<Range>),
    AnyVersion,
}

impl OverrideTree {
    pub(in crate::overrides) fn rule_while_loading(
        &self,
        ctx: Context,
        name: &str,
        raw_spec: &str,
        current: Context,
    ) -> Context {
        let mut rules = self.rules_named(ctx?, name);
        let spec = match raw_spec {
            "" => self.applied_spec(current, name).map_or("", |(raw, _)| raw),
            raw_spec => raw_spec,
        };
        rules
            .find(|&rule| {
                let Some(key_range) = &self.sets[rule].key_range else {
                    return true;
                };
                match loading_spec(spec) {
                    LoadingSpec::Range(range) => {
                        range.is_some_and(|range| range.intersects(key_range))
                    }
                    LoadingSpec::AnyVersion => true,
                }
            })
            .or(ctx)
    }
}

fn loading_spec(spec: &str) -> LoadingSpec {
    if let Some(range) = git_spec_range(spec) {
        return LoadingSpec::Range(range.and_then(|range| any_range(&range)));
    }
    let spec = match spec.get(..4) {
        Some(prefix) if prefix.eq_ignore_ascii_case("npm:") => {
            let alias = &spec[4..];
            match alias.get(1..).and_then(|rest| rest.find('@')) {
                Some(at) => &alias[at + 2..],
                None => "",
            }
        }
        _ => spec,
    };
    any_range(spec).map_or(LoadingSpec::AnyVersion, |range| {
        LoadingSpec::Range(Some(range))
    })
}

fn any_range(spec: &str) -> Option<Range> {
    match spec.trim() {
        "" | "*" => Some(Range::any()),
        spec => Range::parse(spec).or_else(|| parse_loose_range(spec)),
    }
}
