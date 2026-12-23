//! The `connect-src` of the app's CSP for the direct upload (section 10 of the spec): the
//! browser's `PUT` to an S3 disk goes to another origin, which the policy has to let through.

use super::config::StorageConfig;

/// The origins the browser sends uploads to: the address of the presigned URLs of each S3 disk
/// with `direct_upload: true` (the `public_endpoint`'s, or the server's). Read from the config
/// before the harness's swap. The local disk is the app's own origin.
#[cfg(feature = "s3")]
pub(crate) fn upload_origins(config: &StorageConfig) -> Vec<String> {
    let mut origins = Vec::new();
    for disk in config.disks.values() {
        if let super::config::DiskConfig::S3(s3) = disk
            && s3.direct_upload
        {
            let endpoint = s3.public_endpoint.as_deref().or(s3.endpoint.as_deref());
            let Ok(address) =
                super::s3::Address::new(endpoint, &s3.bucket, &s3.region, s3.path_style)
            else {
                continue;
            };
            if let Some(origin) = origin_of(&address.bucket())
                && !origins.contains(&origin)
            {
                origins.push(origin);
            }
        }
    }
    origins
}

/// Without the `s3` feature there is no S3 disk.
#[cfg(not(feature = "s3"))]
pub(crate) fn upload_origins(_config: &StorageConfig) -> Vec<String> {
    Vec::new()
}

/// `scheme://host[:port]` of `url`.
#[cfg(feature = "s3")]
fn origin_of(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    Some(url.origin().ascii_serialization()).filter(|origin| origin != "null")
}

/// `policy` with `origins` let through `connect-src`, in each policy of a comma list:
/// - with a `connect-src`, the origins join it;
/// - else, with a `default-src`, a `connect-src` is born with its sources and the origins;
/// - else the policy stays as it is.
///
/// A `connect-src 'none'` loses the `'none'`, which cannot stand with another source.
pub(crate) fn with_connect_origins(policy: &str, origins: &[String]) -> String {
    if origins.is_empty() {
        return policy.to_string();
    }
    policy
        .split(',')
        .map(|one| one_policy(one, origins))
        .collect::<Vec<_>>()
        .join(",")
}

fn one_policy(policy: &str, origins: &[String]) -> String {
    let directives: Vec<&str> = policy.split(';').collect();
    let name_of = |directive: &str| {
        directive
            .split_ascii_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let add = |sources: Vec<&str>| {
        let mut sources: Vec<String> = sources
            .into_iter()
            .filter(|source| !source.eq_ignore_ascii_case("'none'"))
            .map(str::to_string)
            .collect();
        for origin in origins {
            if !sources.iter().any(|source| source == origin) {
                sources.push(origin.clone());
            }
        }
        sources.join(" ")
    };
    if let Some(index) = directives.iter().position(|d| name_of(d) == "connect-src") {
        let mut out: Vec<String> = directives.iter().map(|d| d.to_string()).collect();
        let sources: Vec<&str> = directives[index].split_ascii_whitespace().skip(1).collect();
        let leading =
            &directives[index][..directives[index].len() - directives[index].trim_start().len()];
        out[index] = format!("{leading}connect-src {}", add(sources));
        return out.join(";");
    }
    if let Some(default) = directives.iter().find(|d| name_of(d) == "default-src") {
        let sources: Vec<&str> = default.split_ascii_whitespace().skip(1).collect();
        let trimmed = policy.trim_end();
        let separator = if trimmed.ends_with(';') || trimmed.is_empty() {
            " "
        } else {
            "; "
        };
        return format!(
            "{trimmed}{separator}connect-src {}{}",
            add(sources),
            &policy[trimmed.len()..]
        );
    }
    policy.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origins() -> Vec<String> {
        vec!["https://media.s3.us-east-1.amazonaws.com".to_string()]
    }

    #[test]
    fn the_origin_joins_the_connect_src() {
        assert_eq!(
            with_connect_origins(
                "default-src 'self'; connect-src 'self' wss://x.test",
                &origins()
            ),
            "default-src 'self'; connect-src 'self' wss://x.test https://media.s3.us-east-1.amazonaws.com"
        );
        // Already there: once.
        let policy = "connect-src https://media.s3.us-east-1.amazonaws.com";
        assert_eq!(with_connect_origins(policy, &origins()), policy);
        // 'none' gives way.
        assert_eq!(
            with_connect_origins("default-src 'self'; connect-src 'none'", &origins()),
            "default-src 'self'; connect-src https://media.s3.us-east-1.amazonaws.com"
        );
    }

    #[test]
    fn a_connect_src_is_born_from_the_default_src() {
        assert_eq!(
            with_connect_origins("default-src 'self' https://cdn.test; img-src *", &origins()),
            "default-src 'self' https://cdn.test; img-src *; connect-src 'self' https://cdn.test \
             https://media.s3.us-east-1.amazonaws.com"
        );
        assert_eq!(
            with_connect_origins("default-src 'self';", &origins()),
            "default-src 'self'; connect-src 'self' https://media.s3.us-east-1.amazonaws.com"
        );
    }

    #[test]
    fn without_either_nothing_changes() {
        let policy = "img-src 'self'; frame-ancestors 'none'";
        assert_eq!(with_connect_origins(policy, &origins()), policy);
        assert_eq!(with_connect_origins("", &origins()), "");
        assert_eq!(
            with_connect_origins("default-src 'self'", &[]),
            "default-src 'self'"
        );
    }

    #[test]
    fn each_policy_of_a_list() {
        assert_eq!(
            with_connect_origins(
                "default-src 'self', connect-src 'self'; img-src *",
                &origins()
            ),
            "default-src 'self'; connect-src 'self' https://media.s3.us-east-1.amazonaws.com, \
             connect-src 'self' https://media.s3.us-east-1.amazonaws.com; img-src *"
        );
    }

    #[test]
    fn the_directive_name_is_case_insensitive() {
        assert_eq!(
            with_connect_origins("Connect-Src 'self'", &origins()),
            "connect-src 'self' https://media.s3.us-east-1.amazonaws.com"
        );
    }
}
