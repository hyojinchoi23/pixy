use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::utils::http::HttpHeaders;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const UNSIGNABLE: [&str; 15] = [
    "authorization",
    "cache-control",
    "connection",
    "expect",
    "from",
    "keep-alive",
    "max-forwards",
    "pragma",
    "referer",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "user-agent",
    "x-amzn-trace-id",
];

#[derive(Clone)]
pub(super) struct SigningKeys {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

pub(super) struct SigningScope<'a> {
    pub region: &'a str,
    pub service: &'a str,
    pub now_ms: i64,
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    // INFALLIBLE: HMAC accepts keys of any length
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(super) fn encode_path_segment(value: &str) -> String {
    encode_component(value)
}

fn canonical_path(path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let leading = if path.starts_with('/') { "/" } else { "" };
    let trailing = if !segments.is_empty() && path.ends_with('/') {
        "/"
    } else {
        ""
    };
    let normalized = format!("{leading}{}{trailing}", segments.join("/"));
    encode_component(&normalized).replace("%2F", "/")
}

fn canonical_query(query: Option<&str>) -> String {
    let Some(query) = query.filter(|query| !query.is_empty()) else {
        return String::new();
    };
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (name.to_owned(), value.to_owned())
        })
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = u32::try_from(doy - (153 * mp + 2) / 5 + 1).unwrap_or(1);
    let month = u32::try_from(if mp < 10 { mp + 3 } else { mp - 9 }).unwrap_or(1);
    (if month <= 2 { year + 1 } else { year }, month, day)
}

pub(super) fn amz_date(now_ms: i64) -> String {
    let seconds = now_ms.div_euclid(1000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let in_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        in_day / 3600,
        (in_day % 3600) / 60,
        in_day % 60
    )
}

pub(super) struct SignedRequest {
    pub headers: HttpHeaders,
}

pub(super) struct SigningRequest<'a> {
    pub method: &'a str,
    pub host: &'a str,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub headers: &'a HttpHeaders,
    pub body: &'a [u8],
}

pub(super) fn sign(
    request: &SigningRequest<'_>,
    keys: &SigningKeys,
    scope: &SigningScope<'_>,
) -> SignedRequest {
    let SigningRequest {
        method,
        host,
        path,
        query,
        headers,
        body,
    } = *request;
    let date_time = amz_date(scope.now_ms);
    let date = &date_time[..8];
    let mut signed = HttpHeaders::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if UNSIGNABLE.contains(&lower.as_str())
            || lower.starts_with("proxy-")
            || lower.starts_with("sec-")
        {
            continue;
        }
        signed.insert(lower, value.clone());
    }
    let payload_hash = hex::encode(Sha256::digest(body));
    signed.insert("host".into(), host.into());
    signed.insert("x-amz-date".into(), date_time.clone());
    signed.insert("x-amz-content-sha256".into(), payload_hash.clone());
    if let Some(token) = &keys.session_token {
        signed.insert("x-amz-security-token".into(), token.clone());
    }
    let canonical_headers: String = signed
        .iter()
        .map(|(name, value)| {
            format!(
                "{name}:{}\n",
                value.split_whitespace().collect::<Vec<_>>().join(" ")
            )
        })
        .collect();
    let signed_names = signed.keys().cloned().collect::<Vec<_>>().join(";");
    let canonical_request = format!(
        "{method}\n{}\n{}\n{canonical_headers}\n{signed_names}\n{payload_hash}",
        canonical_path(path),
        canonical_query(query),
    );
    let credential_scope = format!("{date}/{}/{}/aws4_request", scope.region, scope.service);
    let string_to_sign = format!(
        "{ALGORITHM}\n{date_time}\n{credential_scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );
    let mut key = hmac_sha256(
        format!("AWS4{}", keys.secret_access_key).as_bytes(),
        date.as_bytes(),
    )
    .to_vec();
    for part in [scope.region, scope.service, "aws4_request"] {
        key = hmac_sha256(&key, part.as_bytes()).to_vec();
    }
    let signature = hex::encode(hmac_sha256(&key, string_to_sign.as_bytes()));
    let mut out = headers.clone();
    out.insert("x-amz-date".into(), date_time);
    out.insert("x-amz-content-sha256".into(), payload_hash);
    if let Some(token) = &keys.session_token {
        out.insert("x-amz-security-token".into(), token.clone());
    }
    out.insert(
        "authorization".into(),
        format!(
            "{ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_names}, Signature={signature}",
            keys.access_key_id
        ),
    );
    SignedRequest { headers: out }
}

pub(super) fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const BODY: &str =
        r#"{"messages":[{"role":"user","content":[{"text":"hi"}]}],"inferenceConfig":{}}"#;

    fn keys(token: Option<&str>) -> SigningKeys {
        SigningKeys {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: SECRET.into(),
            session_token: token.map(str::to_owned),
        }
    }

    fn signed(
        host: &str,
        path: &str,
        region: &str,
        extra: &[(&str, &str)],
        token: Option<&str>,
        now_ms: i64,
    ) -> HttpHeaders {
        let mut headers = HttpHeaders::from([("content-type".into(), "application/json".into())]);
        for (name, value) in extra {
            headers.insert((*name).into(), (*value).into());
        }
        sign(
            &SigningRequest {
                method: "POST",
                host,
                path,
                query: None,
                headers: &headers,
                body: BODY.as_bytes(),
            },
            &keys(token),
            &SigningScope {
                region,
                service: "bedrock",
                now_ms,
            },
        )
        .headers
    }

    #[test]
    fn signs_like_the_aws_sdk_signer() {
        let headers = signed(
            "bedrock-runtime.us-east-1.amazonaws.com",
            "/model/us.anthropic.claude-opus-4-8/converse-stream",
            "us-east-1",
            &[("x-custom", "v  a")],
            None,
            1_796_259_723_000,
        );
        assert_eq!(headers["x-amz-date"], "20261203T010203Z");
        assert_eq!(
            headers["x-amz-content-sha256"],
            "b6fff0df2bce132e3ae65a48f7e36f8e452ccf78e220512c6fb609d755d88f3e"
        );
        assert_eq!(
            headers["authorization"],
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261203/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-custom, Signature=02d082daec952b1fee174684b99f82375ec3ceaf6b5d2ba74fbf1319c50ee785"
        );
    }

    #[test]
    fn double_encodes_arn_model_ids_and_signs_the_session_token() {
        let headers = signed(
            "bedrock-runtime.us-west-2.amazonaws.com",
            "/model/arn%3Aaws%3Abedrock%3Aus-west-2%3A123456789012%3Aapplication-inference-profile%2Fabc123/converse-stream",
            "us-west-2",
            &[],
            Some("TOKEN/abc+="),
            1_709_251_199_000,
        );
        assert_eq!(headers["x-amz-security-token"], "TOKEN/abc+=");
        assert_eq!(
            headers["authorization"],
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20240229/us-west-2/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token, Signature=7b35b9847e28da1f6baaa1b7ea90757c5d05c00c7c5b6d00cea211f0290853df"
        );
    }

    #[test]
    fn formats_dates_across_leap_days_and_epoch_edges() {
        assert_eq!(amz_date(0), "19700101T000000Z");
        assert_eq!(amz_date(1_709_251_199_000), "20240229T235959Z");
        assert_eq!(amz_date(1_709_251_200_000), "20240301T000000Z");
    }

    #[test]
    fn computes_ieee_crc32() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn encodes_model_ids_like_extended_encode_uri_component() {
        assert_eq!(
            encode_path_segment(
                "arn:aws:bedrock:us-west-2:1:application-inference-profile/a!b(c)*'"
            ),
            "arn%3Aaws%3Abedrock%3Aus-west-2%3A1%3Aapplication-inference-profile%2Fa%21b%28c%29%2A%27"
        );
    }

    #[test]
    fn escapes_sub_delimiters_in_the_canonical_path_like_the_sdk() {
        assert_eq!(
            canonical_path("/a(b)*!'/model/x/converse-stream"),
            "/a%28b%29%2A%21%27/model/x/converse-stream"
        );
    }
}
