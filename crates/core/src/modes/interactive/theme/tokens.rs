use super::{Slot, TokenDescriptor};

pub const THEME_TOKENS: &[TokenDescriptor] = &[
    TokenDescriptor {
        name: "accent",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "border",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "borderAccent",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "borderMuted",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "success",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "error",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "warning",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "muted",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "dim",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "text",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingText",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "scrollbarTrack",
        slot: Slot::Foreground,
        fallback: Some("muted"),
    },
    TokenDescriptor {
        name: "scrollbarThumb",
        slot: Slot::Foreground,
        fallback: Some("text"),
    },
    TokenDescriptor {
        name: "selectedBg",
        slot: Slot::Background,
        fallback: None,
    },
    TokenDescriptor {
        name: "searchMatchBg",
        slot: Slot::Background,
        fallback: Some("selectedBg"),
    },
    TokenDescriptor {
        name: "searchMatchText",
        slot: Slot::Foreground,
        fallback: Some("text"),
    },
    TokenDescriptor {
        name: "userMessageBg",
        slot: Slot::Background,
        fallback: None,
    },
    TokenDescriptor {
        name: "userMessageText",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "customMessageBg",
        slot: Slot::Background,
        fallback: None,
    },
    TokenDescriptor {
        name: "customMessageText",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "customMessageLabel",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolPendingBg",
        slot: Slot::Background,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolSuccessBg",
        slot: Slot::Background,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolErrorBg",
        slot: Slot::Background,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolTitle",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolOutput",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdHeading",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdLink",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdLinkUrl",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdCode",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdCodeBlock",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdCodeBlockBorder",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdQuote",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdQuoteBorder",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdHr",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "mdListBullet",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolDiffAdded",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolDiffRemoved",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "toolDiffContext",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxComment",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxKeyword",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxFunction",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxVariable",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxString",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxNumber",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxType",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxOperator",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "syntaxPunctuation",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingOff",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingMinimal",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingLow",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingMedium",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingHigh",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingXhigh",
        slot: Slot::Foreground,
        fallback: None,
    },
    TokenDescriptor {
        name: "thinkingMax",
        slot: Slot::Foreground,
        fallback: Some("thinkingXhigh"),
    },
    TokenDescriptor {
        name: "bashMode",
        slot: Slot::Foreground,
        fallback: None,
    },
];
