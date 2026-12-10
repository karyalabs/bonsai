//! GitLab answers 401 both for a token that no longer works and for
//! something the account may not do, such as merging into a branch it
//! has no role for. Only the first is the sign-in's: Sign In Again is
//! offered for it alone, and a refusal says what was refused.
//!
//! And its reads that fill in an answer (who approved, where a fork
//! is): one that wasn't answered leaves what showed, to be asked again.

use bonsai_providers::{ItemState, ProviderKind};
use gpui_kit::TestAppContext;

use super::hosts::{Fake, api, open_pulls};
use super::open_requests::{asked, settle};
use crate::hosted::HostedView;

const KIND: ProviderKind = ProviderKind::GitLab;
/// What GitLab says with every 401.
const UNAUTHORIZED: &str = r#"{"message":"401 Unauthorized"}"#;

#[gpui_kit::test]
fn a_merge_gitlab_refuses_with_401_says_so_and_keeps_the_sign_in(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    fake.host
        .refuse_once("/merge_requests/1/merge", 401, UNAUTHORIZED);
    fake.host.take();
    view.update(cx, HostedView::merge);
    settle(cx);
    let sent = asked(&fake.host.take(), api(KIND));
    // The token was tried on the user, which answered.
    assert!(
        sent.iter()
            .any(|asked| asked == "GET https://gitlab.com/api/v4/user"),
        "the token is checked: {sent:?}"
    );
    assert_eq!(fake.world().state, "open");
    view.read_with(cx, |view, _| {
        let item = view.selected().expect("it stays selected");
        assert_eq!((item.number, item.state), (1, ItemState::Open));
        let error = view.action_error(1).expect("the refusal shows");
        // Before: "The sign-in has expired or was revoked. Sign in to
        // gitlab.com again."
        assert!(error.contains("merge this merge request"), "{error:?}");
        assert!(
            !error.contains("expired") && !error.contains("Sign in to"),
            "{error:?}"
        );
        assert!(!error.contains("401") && !error.contains('{'), "{error:?}");
        // Nothing offers to sign in again, and the list still shows.
        assert!(!view.sign_in_expired());
        assert_eq!(view.error(), None);
        assert_eq!(view.shown().len(), 1);
    });
    // Reading again works as before: the sign-in was never in doubt.
    view.update(cx, HostedView::reload);
    settle(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.sign_in_expired());
        assert_eq!(view.error(), None);
    });
}

#[gpui_kit::test]
fn a_merge_refused_with_401_by_a_token_that_expired_says_to_sign_in(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    fake.host
        .refuse_once("/merge_requests/1/merge", 401, UNAUTHORIZED);
    // The token no longer works anywhere.
    fake.host.fail("/api/v4/user", 1, 401, &[]);
    fake.host.take();
    view.update(cx, HostedView::merge);
    settle(cx);
    assert_eq!(fake.world().state, "open");
    view.read_with(cx, |view, _| {
        let error = view.action_error(1).expect("why shows");
        assert!(error.contains("sign-in has expired"), "{error:?}");
    });
}

#[gpui_kit::test]
fn a_list_gitlab_refuses_with_401_offers_sign_in_only_for_a_dead_token(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    // The list is refused though the token works: said, with no Sign In
    // Again, which wouldn't help.
    fake.host.fail("/merge_requests", 1, 401, &[]);
    fake.host.take();
    view.update(cx, HostedView::reload);
    settle(cx);
    let user = "GET https://gitlab.com/api/v4/user".to_owned();
    let sent = asked(&fake.host.take(), api(KIND));
    assert!(sent.contains(&user), "the token is checked: {sent:?}");
    view.read_with(cx, |view, _| {
        assert!(!view.sign_in_expired(), "{:?}", view.error());
        // Over the rows read before, which stay.
        let error = view.list_stale().expect("the refusal shows").to_owned();
        assert!(
            error.contains("doesn't allow this account to read this"),
            "{error:?}"
        );
        assert!(!error.contains("expired"), "{error:?}");
    });
    // Its token dead, Sign In Again is offered in the list's place.
    fake.host.recover();
    fake.host.fail("/merge_requests", 1, 401, &[]);
    fake.host.fail("/api/v4/user", 1, 401, &[]);
    view.update(cx, HostedView::reload);
    settle(cx);
    let sent = asked(&fake.host.take(), api(KIND));
    assert!(sent.contains(&user), "the token is checked: {sent:?}");
    view.read_with(cx, |view, _| {
        assert!(view.sign_in_expired());
        let error = view.error().expect("the list says why").to_string();
        assert!(error.contains("sign-in has expired"), "{error:?}");
    });
}

#[gpui_kit::test]
fn a_fork_gitlab_didnt_answer_about_stays_a_fork(cx: &mut TestAppContext) {
    let fake = Fake::new(KIND);
    fake.change(|world| world.fork = Some(true));
    let (_workspace, view, cx, _dir) = open_pulls(cx, KIND, &fake.host);
    let fork = |cx: &mut gpui_kit::VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.merge_readiness(1)
                .and_then(|readiness| readiness.fork.as_ref())
                .map(|fork| fork.owner.clone())
        })
    };
    assert_eq!(fork(cx), Some("grace".to_owned()));
    // GitLab is down for the fork's project as the merge is asked about
    // again: the branch is still Grace's fork's. Before, the read went
    // through without the fork, and the branch read as one of the
    // repository itself, to be checked out from the wrong remote.
    fake.host.fail("/api/v4/projects/2", 1, 502, &[]);
    fake.host.take();
    view.update(cx, HostedView::reload);
    // The merge is asked about a moment after the list.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle(cx);
    let sent = asked(&fake.host.take(), api(KIND));
    assert!(
        sent.contains(&"GET https://gitlab.com/api/v4/projects/2".to_owned()),
        "{sent:?}"
    );
    assert_eq!(fork(cx), Some("grace".to_owned()), "{sent:?}");
    // And it is asked about again by itself.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(41));
    settle(cx);
    let sent = asked(&fake.host.take(), api(KIND));
    assert!(
        sent.contains(&"GET https://gitlab.com/api/v4/projects/2".to_owned()),
        "{sent:?}"
    );
    assert_eq!(fork(cx), Some("grace".to_owned()));
    // A fork that is gone since is said to be: the host answered.
    fake.change(|world| world.fork_gone = true);
    view.update(cx, HostedView::reload);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle(cx);
    assert_eq!(fork(cx), None);
}
