//! StashDB and FansDB share file fingerprints. Each service has its own credentials.

pub mod backfill;
pub mod client;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i64)]
pub enum Provider {
    #[default]
    StashDb = 0,
    FansDb = 1,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self { Self::StashDb => "StashDB", Self::FansDb => "FansDB" }
    }

    pub fn host(self) -> &'static str {
        match self { Self::StashDb => "stashdb.org", Self::FansDb => "fansdb.cc" }
    }

    pub fn endpoint(self) -> &'static str {
        match self { Self::StashDb => "https://stashdb.org/graphql", Self::FansDb => "https://fansdb.cc/graphql" }
    }

    pub fn api_key_setting(self) -> &'static str {
        match self {
            Self::StashDb => crate::prefs::KEY_STASHDB_API_KEY,
            Self::FansDb => crate::prefs::KEY_FANSDB_API_KEY,
        }
    }

    pub fn api_source(self) -> &'static str {
        match self { Self::StashDb => "stashdb_api", Self::FansDb => "fansdb_api" }
    }
}

/// StashDB reports whole seconds. Pichouse stores milliseconds.
pub fn durations_match(local_ms: i64, fingerprint_ms: i64, scene_ms: Option<i64>) -> bool {
    let close = |ms: i64| ms > 0 && local_ms.abs_diff(ms) <= 2_000;
    local_ms > 0 && close(fingerprint_ms) && scene_ms.is_none_or(close)
}
