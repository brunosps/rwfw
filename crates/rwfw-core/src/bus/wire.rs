//! The payload of the Postgres driver: a JSON object with `c` (the channel), `i` (the id) and,
//! when there is one, `o` (the origin). The format is stable and documented in `docs/BUS.md`,
//! for a trigger or another service to publish:
//!
//! ```sql
//! PERFORM pg_notify('rwfw_bus', json_build_object('c', 'orders.' || NEW.id, 'i', NEW.id::text)::text);
//! ```
//!
//! Nothing in it changes from one send to the next, so identical messages of one transaction
//! fold into one.

use serde_json::{Map, Value};

use super::{BusError, Message, check_channel, valid_origin};

/// The largest payload Postgres takes (8000 bytes is an error that aborts the transaction).
pub(crate) const MAX_PAYLOAD: usize = 7999;

/// The payload of `message`, raw UTF-8. A checked message stays far below the limit; the size
/// is checked anyway.
pub(crate) fn encode(message: &Message) -> Result<String, BusError> {
    let mut object = Map::new();
    object.insert("c".into(), Value::String(message.channel.clone()));
    object.insert("i".into(), Value::String(message.id.clone()));
    if let Some(origin) = &message.origin {
        object.insert("o".into(), Value::String(origin.clone()));
    }
    let payload = Value::Object(object).to_string();
    if payload.len() > MAX_PAYLOAD {
        return Err(BusError::InvalidMessage(format!(
            "bus message is {} bytes, more than the {MAX_PAYLOAD} Postgres takes",
            payload.len()
        )));
    }
    Ok(payload)
}

/// Why a payload was dropped.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Invalid {
    /// Not a JSON object.
    NotJson,
    /// No `c`, or one that is not a valid channel (the text, cut short).
    Channel(String),
}

/// The message of a payload that came from the database. Only `c` is checked with the rules of
/// a publish: `i` is taken as it comes (up to Postgres's own limit, so a later rwfw with a larger
/// one does not lose messages in a mixed deploy), and an `o` out of format is dropped. A key
/// the bus does not know is ignored.
pub(crate) fn decode(payload: &str) -> Result<Message, Invalid> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(payload) else {
        return Err(Invalid::NotJson);
    };
    let channel = match object.get("c") {
        Some(Value::String(channel)) if check_channel(channel).is_ok() => channel.clone(),
        Some(Value::String(channel)) => return Err(Invalid::Channel(shorten(channel))),
        Some(other) => return Err(Invalid::Channel(shorten(&other.to_string()))),
        None => return Err(Invalid::Channel(String::new())),
    };
    let id = match object.get("i") {
        Some(Value::String(id)) => id.clone(),
        Some(Value::Number(id)) => id.to_string(),
        _ => String::new(),
    };
    let origin = match object.get("o") {
        Some(Value::String(origin)) if valid_origin(origin) => Some(origin.clone()),
        _ => None,
    };
    Ok(Message {
        channel,
        id,
        origin,
    })
}

/// The start of a bad value, for a log line.
fn shorten(text: &str) -> String {
    let mut end = text.len().min(80);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut short: String = text[..end].chars().filter(|c| !c.is_control()).collect();
    if end < text.len() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_and_comes_back() {
        let message = Message::new("orders.42", "42").with_origin("req-1_A");
        let payload = encode(&message).unwrap();
        assert_eq!(payload, r#"{"c":"orders.42","i":"42","o":"req-1_A"}"#);
        assert_eq!(decode(&payload).unwrap(), message);

        let plain = Message::new("blog.posts", 7);
        assert_eq!(encode(&plain).unwrap(), r#"{"c":"blog.posts","i":"7"}"#);
        assert_eq!(decode(&encode(&plain).unwrap()).unwrap(), plain);
    }

    #[test]
    fn the_id_goes_as_raw_utf8() {
        let message = Message::new("a", "ação \"x\" \\");
        let payload = encode(&message).unwrap();
        assert!(payload.contains("ação"), "{payload}");
        assert_eq!(decode(&payload).unwrap(), message);
    }

    #[test]
    fn the_worst_case_stays_below_700_bytes() {
        let message = Message::new("a".repeat(200), "\"".repeat(200)).with_origin("o".repeat(64));
        message.check().unwrap();
        let payload = encode(&message).unwrap();
        assert!(payload.len() < 700, "{} bytes", payload.len());
    }

    #[test]
    fn the_json_of_json_build_object_reads() {
        // What `json_build_object('c', 'orders.42', 'i', '42')::text` gives: spaces after the
        // colons and the commas.
        let message = decode(r#"{"c" : "orders.42", "i" : "42"}"#).unwrap();
        assert_eq!(message, Message::new("orders.42", "42"));
        // A numeric id, and no id at all.
        assert_eq!(decode(r#"{"c":"a","i":42}"#).unwrap().id(), "42");
        assert_eq!(decode(r#"{"c":"a"}"#).unwrap().id(), "");
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let message = decode(r#"{"c":"a","i":"1","v":2,"x":{"y":true}}"#).unwrap();
        assert_eq!(message, Message::new("a", "1"));
    }

    #[test]
    fn a_long_id_is_taken() {
        let id = "x".repeat(5000);
        let payload = format!(r#"{{"c":"a","i":"{id}"}}"#);
        assert_eq!(decode(&payload).unwrap().id(), id);
    }

    #[test]
    fn an_origin_out_of_format_is_dropped() {
        let message = decode(r#"{"c":"a","i":"1","o":"<script>"}"#).unwrap();
        assert_eq!(message.origin(), None);
        assert_eq!(message.channel(), "a");
        let message = decode(r#"{"c":"a","i":"1","o":7}"#).unwrap();
        assert_eq!(message.origin(), None);
    }

    #[test]
    fn garbage_is_dropped() {
        assert_eq!(decode("hello"), Err(Invalid::NotJson));
        assert_eq!(decode("[1,2]"), Err(Invalid::NotJson));
        assert_eq!(decode(r#"{"i":"1"}"#), Err(Invalid::Channel(String::new())));
        assert_eq!(
            decode(r#"{"c":"orders 42"}"#),
            Err(Invalid::Channel("orders 42".into()))
        );
        assert_eq!(decode(r#"{"c":12}"#), Err(Invalid::Channel("12".into())));
        let long = "é".repeat(100);
        let Err(Invalid::Channel(short)) = decode(&format!(r#"{{"c":"{long}"}}"#)) else {
            panic!("a long bad channel is invalid");
        };
        assert!(short.ends_with('…') && short.len() <= 84, "{short}");
    }

    #[test]
    fn the_bus_channels_decode_for_the_listener_to_route() {
        let message = decode(r#"{"c":"rwfw.bus.ping","i":"abc:3"}"#).unwrap();
        assert_eq!(message.channel(), "rwfw.bus.ping");
    }
}
