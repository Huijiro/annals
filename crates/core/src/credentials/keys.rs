//! S3 keys in the AWS `credential_process` format.

use std::fmt;

use jiff::Timestamp;
use serde_json::{Map, Value, json};

/// A set of S3 keys. `Debug` hides every secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Keys {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub expiration: Option<Timestamp>,
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keys")
            .field("expiration", &self.expiration)
            .finish_non_exhaustive()
    }
}

impl Keys {
    /// Reads `credential_process` JSON. The reason for a refusal names the field and never
    /// repeats a value, since the input is secret.
    pub fn from_process_json(bytes: &[u8], now: Timestamp) -> Result<Self, String> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|_| "the output is not credential_process JSON".to_owned())?;
        let Value::Object(fields) = value else {
            return Err("the output is not a JSON object".to_owned());
        };
        if fields.get("Version").and_then(Value::as_u64) != Some(1) {
            return Err("Version must be 1".to_owned());
        }
        let expiration = match text(&fields, "Expiration")? {
            None => None,
            Some(written) => Some(
                written
                    .parse::<Timestamp>()
                    .map_err(|_| "Expiration is not an RFC 3339 time".to_owned())?,
            ),
        };
        Self::checked(
            text(&fields, "AccessKeyId")?.ok_or("AccessKeyId is missing")?,
            text(&fields, "SecretAccessKey")?.ok_or("SecretAccessKey is missing")?,
            text(&fields, "SessionToken")?,
            expiration,
            now,
        )
    }

    /// Validates keys from any source. They end up in HTTP headers, so anything but printable
    /// ASCII is refused.
    pub(super) fn checked(
        access_key_id: String,
        secret_access_key: String,
        session_token: Option<String>,
        expiration: Option<Timestamp>,
        now: Timestamp,
    ) -> Result<Self, String> {
        let printable = |name: &str, value: &str| {
            if !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic()) {
                Ok(())
            } else {
                Err(format!(
                    "{name} is empty or holds spaces or unprintable characters"
                ))
            }
        };
        printable("AccessKeyId", &access_key_id)?;
        printable("SecretAccessKey", &secret_access_key)?;
        if let Some(token) = &session_token {
            printable("SessionToken", token)?;
        }
        if let Some(expiration) = expiration
            && expiration <= now
        {
            return Err(format!("the keys expired at {expiration}"));
        }
        Ok(Self {
            access_key_id,
            secret_access_key,
            session_token,
            expiration,
        })
    }

    /// The `credential_process` JSON, on one line.
    pub fn to_process_json(&self) -> String {
        let mut value = json!({
            "Version": 1,
            "AccessKeyId": self.access_key_id,
            "SecretAccessKey": self.secret_access_key,
        });
        if let Some(token) = &self.session_token {
            value["SessionToken"] = json!(token);
        }
        if let Some(expiration) = self.expiration {
            value["Expiration"] = json!(expiration.to_string());
        }
        value.to_string()
    }
}

/// An optional string field. Some tools write an empty string for "none".
fn text(fields: &Map<String, Value>, name: &str) -> Result<Option<String>, String> {
    match fields.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok((!value.is_empty()).then(|| value.clone())),
        Some(_) => Err(format!("{name} is not a string")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2030-01-01T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn process_json_round_trips() {
        let keys = Keys::from_process_json(
            br#"{"Version":1,"AccessKeyId":"THISISAVERYLONGANDVERYOBVIOUSTESTACCESSKEY",
                "SecretAccessKey":"THISISAVERYLONGANDVERYOBVIOUSTESTSECRET",
                "SessionToken":"THISISAVERYLONGANDVERYOBVIOUSTESTSESSION",
                "Expiration":"2030-01-01T01:00:00+00:00"}"#,
            now(),
        )
        .unwrap();
        assert_eq!(
            keys.expiration,
            Some("2030-01-01T01:00:00Z".parse().unwrap())
        );
        let again = Keys::from_process_json(keys.to_process_json().as_bytes(), now()).unwrap();
        assert_eq!(again, keys);
        assert!(!format!("{keys:?}").contains("OBVIOUSTEST"));
    }

    #[test]
    fn refusals_never_repeat_a_value() {
        let bad = [
            "THISISAVERYLONGANDVERYOBVIOUSTESTSECRET",
            r#"["THISISAVERYLONGANDVERYOBVIOUSTESTSECRET"]"#,
            r#"{"Version":2}"#,
            r#"{"Version":"THISISAVERYLONGANDVERYOBVIOUSTESTSECRET"}"#,
            r#"{"Version":1,"AccessKeyId":"a"}"#,
            r#"{"Version":1,"AccessKeyId":"a","SecretAccessKey":""}"#,
            r#"{"Version":1,"AccessKeyId":"a","SecretAccessKey":7}"#,
            r#"{"Version":1,"AccessKeyId":"a","SecretAccessKey":"THISISA\nOBVIOUSTESTSECRET"}"#,
            r#"{"Version":1,"AccessKeyId":"a","SecretAccessKey":"b","Expiration":"THISISAVERYLONGANDVERYOBVIOUSTESTSECRET"}"#,
            r#"{"Version":1,"AccessKeyId":"a","SecretAccessKey":"b","Expiration":"2029-12-31T23:59:59Z"}"#,
        ];
        for input in bad {
            let reason = Keys::from_process_json(input.as_bytes(), now()).unwrap_err();
            assert!(!reason.contains("OBVIOUSTEST"), "{reason}");
        }
    }
}
