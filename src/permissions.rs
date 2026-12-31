//! One-time decisions shared by the SDK and the managed service.
use crate::protocol::{PermissionOptionId, PermissionOptionKind, RequestPermissionRequest};
use futures::future::BoxFuture;
use std::{collections::HashSet, future::Future, sync::Arc};

/// A decision about one tool call. No decision grants persistent access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionDecision {
    ApproveOnce,
    DenyOnce,
    Cancel,
}

/// Only an offered option ID can be selected. Without a handler the default
/// is to cancel. Prefer [`Permissions::once`] for ordinary tool approvals.
#[derive(Clone)]
pub struct Permissions(pub(crate) Arc<PermissionHandler>);

type PermissionHandler = dyn Fn(RequestPermissionRequest) -> BoxFuture<'static, Option<PermissionOptionId>>
    + Send
    + Sync;

impl Permissions {
    /// Select an exact offered ID, including for harness-specific menus.
    /// Returning `None` cancels the request.
    pub fn new<F, Fut>(handler: F) -> Self
    where
        F: Fn(RequestPermissionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<PermissionOptionId>> + Send + 'static,
    {
        Self(Arc::new(move |request| Box::pin(handler(request))))
    }

    /// Ask about unambiguous one-time options only. Decisions are resolved by
    /// ACP kind, never by label, position or a backend-specific ID. Menus,
    /// ambiguous offers and unavailable decisions cancel the request.
    pub fn once<F, Fut>(handler: F) -> Self
    where
        F: Fn(RequestPermissionRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = PermissionDecision> + Send + 'static,
    {
        Self::new(move |mut request| {
            let review =
                OnceOptions::for_request(&mut request).map(|options| (options, handler(request)));
            async move {
                let (options, decision) = review?;
                match decision.await {
                    PermissionDecision::ApproveOnce => options.allow,
                    PermissionDecision::DenyOnce => options.reject,
                    PermissionDecision::Cancel => None,
                }
                .map(PermissionOptionId::new)
            }
        })
    }
}

pub(crate) fn valid_ids<'a>(mut ids: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = HashSet::new();
    ids.all(|id| !id.trim().is_empty() && seen.insert(id))
}

#[derive(Default)]
pub(crate) struct OnceOptions {
    pub allow: Option<String>,
    pub reject: Option<String>,
}

impl OnceOptions {
    fn for_request(request: &mut RequestPermissionRequest) -> Option<Self> {
        use PermissionOptionKind::*;
        let tool = &request.tool_call;
        if tool.tool_call_id.0.trim().is_empty()
            || tool
                .fields
                .raw_input
                .as_ref()
                .is_some_and(|raw| raw["method"] == "select")
        {
            return None;
        }
        let options = Self::parse(
            request
                .options
                .iter()
                .map(|o| (o.option_id.0.as_ref(), o.kind)),
        )?;
        request
            .options
            .retain(|o| matches!(o.kind, AllowOnce | RejectOnce));
        Some(options)
    }

    // Callers validate IDs across the entire offer before filtering any
    // options. An ID shared with an "always" choice is unsafe to return.
    pub fn parse<'a>(
        options: impl Iterator<Item = (&'a str, PermissionOptionKind)>,
    ) -> Option<Self> {
        use PermissionOptionKind::*;
        let mut found = Self::default();
        for (id, kind) in options {
            match kind {
                AllowOnce if found.allow.is_none() => found.allow = Some(id.into()),
                RejectOnce if found.reject.is_none() => found.reject = Some(id.into()),
                AllowAlways | RejectAlways => {}
                _ => return None,
            }
        }
        (found.allow.is_some() || found.reject.is_some()).then_some(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn binary_review_never_guesses_a_menu_or_missing_decision() {
        let option = json!({"optionId":"entry","name":"First","kind":"allow_once"});
        let request = |options, method| {
            serde_json::from_value(json!({
                "sessionId":"session",
                "toolCall":{"toolCallId":"tool","rawInput":{"method":method}},
                "options":options
            }))
            .unwrap()
        };
        let deny = Permissions::once(|_| async { PermissionDecision::DenyOnce });
        assert!(
            (deny.0)(request(json!([option]), "confirm"))
                .await
                .is_none()
        );

        let review = Permissions::once(|_| async { panic!("unsafe offer reached binary review") });
        assert!(
            (review.0)(request(json!([option]), "select"))
                .await
                .is_none()
        );
        let other = json!({"optionId":"second","name":"Second","kind":"allow_once"});
        assert!(
            (review.0)(request(json!([option, other]), "confirm"))
                .await
                .is_none()
        );
        assert!(!valid_ids(["once", "once"].into_iter()));
        assert!(!valid_ids(["once", "  "].into_iter()));
    }
}
