use pixy_ai::types::{Usage, UsageCost};
use pixy_core::core::usage_totals::combine_usage;

fn usage(total: f64, total_from_provider: Option<bool>) -> Usage {
    Usage {
        input: 1,
        output: 1,
        cache_read: 0,
        cache_write: 0,
        cache_write_1h: None,
        reasoning: None,
        image_output: None,
        total_tokens: 2,
        cost: UsageCost {
            input: 0.0,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
            total,
            total_from_provider,
        },
    }
}

#[test]
fn marks_the_combined_total_as_provider_reported_only_when_both_totals_are() {
    let combined = combine_usage(&usage(1.0, Some(true)), &usage(2.0, Some(true)));
    assert_eq!(combined.cost.total, 3.0);
    assert_eq!(combined.cost.total_from_provider, Some(true));
    for (first, second) in [(Some(true), None), (None, Some(true)), (None, None)] {
        assert_eq!(
            combine_usage(&usage(1.0, first), &usage(2.0, second))
                .cost
                .total_from_provider,
            Some(false)
        );
    }
}

#[test]
fn sums_image_output_tokens_when_either_side_reports_them() {
    let with = |image_output| Usage {
        image_output,
        ..usage(1.0, None)
    };
    assert_eq!(
        combine_usage(&with(Some(3)), &usage(2.0, None)).image_output,
        Some(3)
    );
    assert_eq!(
        combine_usage(&with(Some(3)), &with(Some(4))).image_output,
        Some(7)
    );
    assert_eq!(
        combine_usage(&usage(1.0, None), &usage(2.0, None)).image_output,
        None
    );
}
