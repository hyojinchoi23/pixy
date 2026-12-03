#![forbid(unsafe_code)]

/// Port of `defineTelemetrySchema` (`packages/telemetry/src/index.ts:179`).
pub fn define_telemetry_schema(schema: serde_json::Value) -> Result<serde_json::Value, String> {
    // INFALLIBLE: The source returns the input schema unchanged.
    Ok(pixy_telemetry::define_telemetry_schema(schema))
}
