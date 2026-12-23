//! OTLP protobuf fields shared by the canary and hook exporter.
use crate::canary::Attempt;
use anyhow::Result;

fn varint(mut value: usize, out: &mut Vec<u8>) {
    while value >= 128 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

pub fn field(number: u8, bytes: &[u8], out: &mut Vec<u8>) {
    out.push((number << 3) | 2);
    varint(bytes.len(), out);
    out.extend_from_slice(bytes);
}

pub fn fixed64_field(number: u8, value: u64, out: &mut Vec<u8>) {
    out.push((number << 3) | 1);
    out.extend_from_slice(&value.to_le_bytes());
}

pub fn otlp_kv(key: &str, val: &str, out: &mut Vec<u8>) {
    let mut any = Vec::new();
    field(1, val.as_bytes(), &mut any);
    let mut kv = Vec::new();
    field(1, key.as_bytes(), &mut kv);
    field(2, &any, &mut kv);
    field(1, &kv, out);
}

pub fn otlp_span_kv(key: &str, val: &str, out: &mut Vec<u8>) {
    let mut any = Vec::new();
    field(1, val.as_bytes(), &mut any);
    let mut kv = Vec::new();
    field(1, key.as_bytes(), &mut kv);
    field(2, &any, &mut kv);
    field(9, &kv, out);
}

pub fn varint_field(number: u8, value: usize, out: &mut Vec<u8>) {
    out.push(number << 3);
    varint(value, out);
}

pub fn canary_payload(attempt: &Attempt) -> Result<Vec<u8>> {
    let id = u128::from_str_radix(&attempt.trace_id, 16)?.to_be_bytes();
    let start = attempt.sent_at_ms * 1_000_000;
    let mut resource = Vec::new();
    otlp_kv("service.name", "keel-canary", &mut resource);
    otlp_kv("host.name", &attempt.host, &mut resource);
    let mut span = Vec::new();
    field(1, &id, &mut span);
    field(2, &id[..8], &mut span);
    field(5, b"keel.tracing.canary", &mut span);
    fixed64_field(7, start, &mut span);
    fixed64_field(8, start + 1_000_000, &mut span);
    otlp_span_kv("host.name", &attempt.host, &mut span);
    let mut scope = Vec::new();
    field(2, &span, &mut scope);
    let mut resource_spans = Vec::new();
    field(1, &resource, &mut resource_spans);
    field(2, &scope, &mut resource_spans);
    let mut request = Vec::new();
    field(1, &resource_spans, &mut request);
    Ok(request)
}
