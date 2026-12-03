use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::{
    SpanAttributes, TelemetryContext, TelemetryHandle, TelemetrySchemaDefinition,
    TelemetryStartAttributeDefinition,
};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InstrumentOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistogramOptions {
    #[serde(flatten)]
    pub instrument: InstrumentOptions,
    /// Bucket hints; callers supply finite, strictly increasing values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boundaries: Option<Vec<f64>>,
}

pub trait TelemetryCounter: Send + Sync {
    fn add(&self, value: f64, attributes: Option<&SpanAttributes>);
}

pub trait TelemetryUpDownCounter: Send + Sync {
    fn add(&self, value: f64, attributes: Option<&SpanAttributes>);
}

pub trait TelemetryHistogram: Send + Sync {
    fn record(
        &self,
        value: f64,
        attributes: Option<&SpanAttributes>,
        context: Option<&dyn TelemetryContext>,
    );
}

pub type CounterHandle = TelemetryHandle<dyn TelemetryCounter>;
pub type UpDownCounterHandle = TelemetryHandle<dyn TelemetryUpDownCounter>;
pub type HistogramHandle = TelemetryHandle<dyn TelemetryHistogram>;

/// Optional capability with synchronous instrument factories and recording methods.
pub trait TelemetryMetrics: Send + Sync {
    fn counter(&self, name: &str, options: Option<&InstrumentOptions>) -> CounterHandle;
    fn up_down_counter(
        &self,
        name: &str,
        options: Option<&InstrumentOptions>,
    ) -> UpDownCounterHandle;
    fn histogram(&self, name: &str, options: Option<&HistogramOptions>) -> HistogramHandle;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MetricKind {
    Counter,
    UpDownCounter,
    Histogram,
}

pub type TelemetryMetricAttributeDefinition = TelemetryStartAttributeDefinition;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TelemetryMetricDefinition {
    pub kind: MetricKind,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub attributes: IndexMap<String, TelemetryMetricAttributeDefinition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boundaries: Option<Vec<f64>>,
}

pub struct TypedTelemetryMetrics<'a> {
    metrics: &'a dyn TelemetryMetrics,
    definitions: IndexMap<&'a str, &'a TelemetryMetricDefinition>,
}

impl TypedTelemetryMetrics<'_> {
    fn instrument_options(&self, name: &str) -> Option<InstrumentOptions> {
        let definition = self.definitions.get(name)?;
        Some(InstrumentOptions {
            description: Some(definition.description.clone()),
            unit: definition.unit.clone(),
        })
    }

    pub fn counter(&self, name: &str) -> CounterHandle {
        self.metrics
            .counter(name, self.instrument_options(name).as_ref())
    }

    pub fn up_down_counter(&self, name: &str) -> UpDownCounterHandle {
        self.metrics
            .up_down_counter(name, self.instrument_options(name).as_ref())
    }

    pub fn histogram(&self, name: &str) -> HistogramHandle {
        let options = self
            .instrument_options(name)
            .map(|instrument| HistogramOptions {
                instrument,
                boundaries: self
                    .definitions
                    .get(name)
                    .and_then(|definition| definition.boundaries.clone()),
            });
        self.metrics.histogram(name, options.as_ref())
    }
}

/// Binds instrument names to metadata from one or more schemas.
pub fn create_typed_metrics<'a>(
    metrics: &'a dyn TelemetryMetrics,
    schemas: &'a [TelemetrySchemaDefinition],
) -> TypedTelemetryMetrics<'a> {
    let definitions = schemas
        .iter()
        .filter_map(|schema| schema.metrics.as_ref())
        .flat_map(|metrics| {
            metrics
                .iter()
                .map(|(name, definition)| (name.as_str(), definition))
        })
        .collect();
    TypedTelemetryMetrics {
        metrics,
        definitions,
    }
}
