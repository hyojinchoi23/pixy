use std::panic::{AssertUnwindSafe, resume_unwind};
use std::rc::Rc;

use futures::{FutureExt, future::LocalBoxFuture};

use crate::{
    RecordedTelemetryMeasurement, RecordedTelemetrySpan, TelemetryContext, TelemetryMetrics,
    TelemetryPropagation,
};

/// A fresh adapter instance and normalized snapshot reader owned by one conformance case.
pub trait TelemetryAdapterFixture: 'static {
    fn context(&self) -> &dyn TelemetryContext;
    fn metrics(&self) -> Option<&dyn TelemetryMetrics> {
        None
    }
    fn propagation(&self) -> Option<&dyn TelemetryPropagation> {
        None
    }
    fn get_metrics(&self) -> Option<LocalBoxFuture<'_, Vec<RecordedTelemetryMeasurement>>> {
        None
    }
    fn get_spans(&self) -> LocalBoxFuture<'_, Vec<RecordedTelemetrySpan>>;
    fn dispose(self: Box<Self>) -> LocalBoxFuture<'static, ()> {
        async move { drop(self) }.boxed_local()
    }
}

pub type TelemetryAdapterFixtureFactory =
    Rc<dyn Fn() -> LocalBoxFuture<'static, Box<dyn TelemetryAdapterFixture>>>;

pub(crate) type ConformanceTest = for<'a> fn(
    &'a dyn TelemetryAdapterFixture,
    &'a TelemetryAdapterFixtureFactory,
) -> LocalBoxFuture<'a, ()>;

/// A runner-independent conformance case that can be registered with any test framework.
pub struct TelemetryAdapterConformanceCase {
    pub group: &'static str,
    pub name: &'static str,
    pub(crate) factory: TelemetryAdapterFixtureFactory,
    pub(crate) test: ConformanceTest,
}

impl TelemetryAdapterConformanceCase {
    pub async fn run(&self) {
        using_fixture(&self.factory, async |fixture| {
            (self.test)(fixture, &self.factory).await;
        })
        .await;
    }
}

pub(crate) async fn using_fixture(
    factory: &TelemetryAdapterFixtureFactory,
    test: impl AsyncFnOnce(&dyn TelemetryAdapterFixture),
) {
    let fixture = factory().await;
    let result = AssertUnwindSafe(async { test(&*fixture).await })
        .catch_unwind()
        .await;
    fixture.dispose().await;
    if let Err(panic) = result {
        resume_unwind(panic);
    }
}
