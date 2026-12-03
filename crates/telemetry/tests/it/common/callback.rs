use pixy_telemetry::SpanFailure;

pub fn okay<T>(value: T) -> Result<T, SpanFailure<()>> {
    Ok(value)
}
