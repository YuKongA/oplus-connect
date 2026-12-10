use crate::client::CastRequestRejected;
use crate::i18n::{Locale, Message};
use anyhow::{Error, Result};
use std::{
    fmt::{self, Write},
    sync::Arc,
};

#[derive(Debug)]
struct Diagnostic {
    key: &'static str,
    cause: Option<Error>,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = Locale::English.text(self.key);
        // Alternate anyhow display prints the source after the context.
        formatter.write_str(text.strip_suffix(": %{detail}").unwrap_or(text))
    }
}

impl std::error::Error for Diagnostic {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.as_ref().map(|cause| cause.as_ref())
    }
}

#[derive(Debug)]
struct CombinedError {
    first: Error,
    second: Error,
}

impl fmt::Display for CombinedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:#}; {:#}", self.first, self.second)
    }
}

impl std::error::Error for CombinedError {}

pub(crate) fn error(key: &'static str) -> Error {
    Error::new(Diagnostic { key, cause: None })
}

pub(crate) fn context(key: &'static str, cause: impl Into<Error>) -> Error {
    Error::new(Diagnostic {
        key,
        cause: Some(cause.into()),
    })
}

pub(crate) fn combined(first: Error, second: Error) -> Error {
    Error::new(CombinedError { first, second })
}

pub(crate) trait LocalizedContext<T> {
    fn localized(self, key: &'static str) -> Result<T>;
}

impl<T, E: Into<Error>> LocalizedContext<T> for std::result::Result<T, E> {
    fn localized(self, key: &'static str) -> Result<T> {
        self.map_err(|cause| context(key, cause))
    }
}

impl<T> LocalizedContext<T> for Option<T> {
    fn localized(self, key: &'static str) -> Result<T> {
        self.ok_or_else(|| error(key))
    }
}

pub(crate) fn remote_error(reason: Option<String>, fallback: &'static str) -> Error {
    match reason {
        Some(reason) => Error::msg(reason),
        None => error(fallback),
    }
}

pub(crate) fn message(error: Error) -> Message {
    Message::Diagnostic(Arc::new(error))
}

pub(crate) fn render(error: &Error, locale: Locale) -> String {
    let mut output = String::new();
    render_chain(&mut output, error, locale);
    output
}

fn render_chain(output: &mut String, error: &Error, locale: Locale) {
    for (index, cause) in error.chain().enumerate() {
        if index > 0 {
            output.push_str(locale.text("diagnostics.cause_separator"));
        }
        if let Some(diagnostic) = cause.downcast_ref::<Diagnostic>() {
            let text = locale.text(diagnostic.key);
            if let Some(source) = &diagnostic.cause
                && let Some((prefix, suffix)) = text.split_once("%{detail}")
            {
                output.push_str(prefix);
                render_chain(output, source, locale);
                output.push_str(suffix);
                break;
            }
            output.push_str(text);
        } else if let Some(combined) = cause.downcast_ref::<CombinedError>() {
            render_chain(output, &combined.first, locale);
            output.push_str(locale.text("diagnostics.combined_separator"));
            render_chain(output, &combined.second, locale);
        } else if let Some(rejection) = cause.downcast_ref::<CastRequestRejected>() {
            output.push_str(rejection.text(locale));
        } else {
            let _ = write!(output, "{cause}");
        }
    }
}

pub(crate) fn reverse_reason(data: &serde_json::Value) -> Option<Error> {
    let reason = data
        .get("reason")?
        .as_str()
        .filter(|reason| !reason.is_empty())?;
    // Only daemon-authored codes are translated. The reason is the fallback for
    // errors from the peer and for codes from a newer daemon.
    let key = match data.get("reason_code").and_then(|value| value.as_str()) {
        Some("busy") => "diagnostics.reverse.busy",
        Some("already_connected") => "diagnostics.reverse.already_connected",
        Some("dial_timeout") => "diagnostics.reverse.dial_timeout",
        Some("dial_failed") => "diagnostics.reverse.dial_failed",
        Some("approval_timeout") => "diagnostics.reverse.approval_timeout",
        Some("ukey2_response_invalid") => "diagnostics.reverse.ukey2_response_invalid",
        Some("connection_rejected") => "diagnostics.reverse.connection_rejected",
        Some("ukey2_negotiation_failed") => "diagnostics.reverse.ukey2_negotiation_failed",
        Some("ukey2_secret_missing") => "diagnostics.reverse.ukey2_secret_missing",
        Some("ksc_unavailable") => "diagnostics.reverse.ksc_unavailable",
        Some("secure_sync_unencrypted") => "diagnostics.reverse.secure_sync_unencrypted",
        Some("secure_sync_invalid") => "diagnostics.reverse.secure_sync_invalid",
        Some("secure_sync_rejected") => "diagnostics.reverse.secure_sync_rejected",
        Some("sync_response_invalid") => "diagnostics.reverse.sync_response_invalid",
        Some("sync_not_returned") => "diagnostics.reverse.sync_not_returned",
        Some("sync_data_invalid") => "diagnostics.reverse.sync_data_invalid",
        Some("scp_response_invalid") => "diagnostics.reverse.scp_response_invalid",
        Some("scp_message_unexpected") => "diagnostics.reverse.scp_message_unexpected",
        Some("send_failed") => "diagnostics.reverse.send_failed",
        Some("response_timeout") => "diagnostics.reverse.response_timeout",
        Some("read_failed") => "diagnostics.reverse.read_failed",
        Some("frame_too_long") => "diagnostics.reverse.frame_too_long",
        _ => return Some(Error::msg(reason.to_owned())),
    };
    Some(
        match data.get("reason_detail").and_then(|value| value.as_str()) {
            Some(detail) => context(key, Error::msg(detail.to_owned())),
            None => error(key),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn connection_error_keeps_its_detail_when_the_locale_changes() {
        let data = json!({
            "reason": "Could not connect to the device: Connection refused",
            "reason_code": "dial_failed",
            "reason_detail": "Connection refused",
        });
        let message = message(context(
            "device.connection_failed",
            reverse_reason(&data).unwrap(),
        ));
        assert_eq!(
            message.render(Locale::English).as_str(),
            "Connection failed: Could not connect to the device: Connection refused"
        );
        assert_eq!(
            message.render(Locale::SimplifiedChinese).as_str(),
            "连接失败：无法连接设备：Connection refused"
        );
    }

    #[test]
    fn connection_error_keeps_peer_and_unrecognized_daemon_reasons() {
        for data in [
            json!({"reason": "Peer refused"}),
            json!({"reason": "Peer refused", "reason_code": "new_daemon_code"}),
        ] {
            let error = reverse_reason(&data).unwrap();
            assert_eq!(render(&error, Locale::SimplifiedChinese), "Peer refused");
        }
        assert!(reverse_reason(&json!({"reason": ""})).is_none());
    }
}
