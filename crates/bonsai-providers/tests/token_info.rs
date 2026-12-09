//! Token health: scopes, expiry and missing scopes, against recorded answers.

mod recorded;

use bonsai_providers::{
    AzureDevOps, Bitbucket, BitbucketCredential, Error, Expiry, GitHub, GitLab, Gitea, Method,
    Provider, TokenKind,
};
use futures::executor::block_on;
use recorded::{Recorded, json, with_header};

const USER: &str = r#"{"login":"ada","name":"Ada","avatar_url":null}"#;

fn scopes(info: &bonsai_providers::TokenInfo) -> Vec<String> {
    info.shortfalls.iter().map(|s| s.scope.clone()).collect()
}

#[test]
fn github_reads_a_classic_tokens_scopes_and_expiry() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.github.com/user",
            with_header(
                with_header(json(200, USER), "X-OAuth-Scopes", "repo, read:org"),
                "github-authentication-token-expiration",
                "2026-12-20 09:30:00 UTC",
            ),
        ),
        // No expiration header: a classic token that never expires.
        (
            Method::Get,
            "https://api.github.com/user",
            with_header(json(200, USER), "X-OAuth-Scopes", ""),
        ),
    ]);
    let github = GitHub::new(&client);
    let info = block_on(github.token_info("ghp_abc")).unwrap();
    assert_eq!(info.kind, TokenKind::Classic);
    assert_eq!(
        info.scopes.as_deref(),
        Some(&["repo".to_owned(), "read:org".to_owned()][..])
    );
    assert_eq!(info.expiry, Expiry::At(1_797_759_000));
    assert_eq!(
        scopes(&info),
        ["workflow", "write:public_key", "write:ssh_signing_key"]
    );
    assert_eq!(
        info.shortfalls[0].text(),
        "Can't push changes to workflows in .github/workflows: add the workflow scope"
    );
    assert_eq!(info.note, None);

    let bare = block_on(github.token_info("ghp_bare")).unwrap();
    assert_eq!(bare.expiry, Expiry::Never);
    assert_eq!(bare.scopes, Some(Vec::new()));
    assert_eq!(scopes(&bare)[..2], ["repo", "read:org"]);
    assert!(client.finished());
}

#[test]
fn github_doesnt_guess_a_fine_grained_tokens_permissions() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://ghe.example.com/api/v3/user",
        with_header(
            json(200, USER),
            "GitHub-Authentication-Token-Expiration",
            "2026-12-31 00:00:00 -0800",
        ),
    )]);
    let github = GitHub::enterprise(&client, "ghe.example.com");
    let info = block_on(github.token_info("github_pat_abc")).unwrap();
    assert_eq!(info.kind, TokenKind::FineGrained);
    assert_eq!(info.scopes, None);
    assert_eq!(scopes(&info), Vec::<String>::new());
    assert!(info.note.unwrap().contains("fine-grained"));
    // Midnight in UTC-8 is 08:00 UTC.
    assert_eq!(info.expiry, Expiry::At(1_798_704_000));
}

#[test]
fn github_names_the_missing_scope_sso_and_permission_on_a_refusal() {
    let refused = |body: &str| json(403, body);
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/user/keys",
            with_header(
                with_header(
                    refused(r#"{"message":"You need admin access"}"#),
                    "X-OAuth-Scopes",
                    "repo",
                ),
                "X-Accepted-OAuth-Scopes",
                "admin:public_key, write:public_key",
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/acme/engine",
            with_header(
                refused(r#"{"message":"Resource protected by organization SAML enforcement."}"#),
                "X-GitHub-SSO",
                "required; url=https://github.com/orgs/acme/sso?authorization_request=XYZ",
            ),
        ),
        (
            Method::Get,
            "https://api.github.com/repos/acme/app",
            with_header(
                refused(r#"{"message":"Resource not accessible by personal access token"}"#),
                "X-Accepted-GitHub-Permissions",
                "contents=read; pull_requests=read",
            ),
        ),
        // Scopes that do cover the request: GitHub's own message stays.
        (
            Method::Get,
            "https://api.github.com/repos/acme/web",
            with_header(
                with_header(
                    refused(r#"{"message":"Repository access blocked"}"#),
                    "X-OAuth-Scopes",
                    "repo",
                ),
                "X-Accepted-OAuth-Scopes",
                "repo",
            ),
        ),
    ]);
    let github = GitHub::new(&client);
    let error = block_on(github.add_ssh_key(
        "t",
        "Bonsai",
        "ssh-ed25519 AAAA",
        bonsai_providers::KeyUse::SignIn,
    ))
    .unwrap_err();
    assert_eq!(
        error,
        Error::MissingScope {
            host: "github.com".into(),
            scopes: vec!["admin:public_key".into(), "write:public_key".into()],
        }
    );
    assert_eq!(
        error.to_string(),
        "This token doesn't have the admin:public_key or write:public_key scope this needs. Add it to the token on github.com, or create a new token with it."
    );

    let sso = block_on(github.repository("t", "acme/engine")).unwrap_err();
    assert_eq!(
        sso,
        Error::SsoRequired {
            host: "github.com".into(),
            url: Some("https://github.com/orgs/acme/sso?authorization_request=XYZ".into()),
        }
    );
    assert!(sso.to_string().contains("Authorize this token for SSO"));

    let permission = block_on(github.repository("t", "acme/app")).unwrap_err();
    assert_eq!(
        permission.to_string(),
        "This fine-grained token doesn't have the Contents (read) or Pull requests (read) permission this needs. Edit the token on github.com to grant it."
    );

    assert_eq!(
        block_on(github.repository("t", "acme/web")),
        Err(Error::Rejected("Repository access blocked".into()))
    );
    assert!(client.finished());
}

#[test]
fn gitlab_reads_an_access_token_or_an_oauth_token() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://gitlab.com/api/v4/personal_access_tokens/self",
            json(
                200,
                r#"{"id":4,"name":"Bonsai","revoked":false,"scopes":["read_api","read_repository"],"active":true,"expires_at":"2026-12-19"}"#,
            ),
        ),
        (
            Method::Get,
            "https://gitlab.com/api/v4/personal_access_tokens/self",
            json(401, r#"{"message":"401 Unauthorized"}"#),
        ),
        (
            Method::Get,
            "https://gitlab.com/oauth/token/info",
            json(
                200,
                r#"{"resource_owner_id":1,"scope":["api"],"expires_in":null,"application":{"uid":"x"},"created_at":1}"#,
            ),
        ),
    ]);
    let gitlab = GitLab::new(&client);
    let info = block_on(gitlab.token_info("glpat-abc")).unwrap();
    assert_eq!(info.kind, TokenKind::Personal);
    assert_eq!(info.expiry, Expiry::At(1_797_638_400));
    assert_eq!(scopes(&info), ["api", "write_repository"]);
    assert_eq!(
        info.shortfalls[0].text(),
        "Can't open, comment on, approve or merge merge requests: add the api scope"
    );

    let oauth = block_on(gitlab.token_info("oauth")).unwrap();
    assert_eq!(oauth.kind, TokenKind::OAuth);
    assert_eq!(oauth.expiry, Expiry::Never);
    assert_eq!(scopes(&oauth), Vec::<String>::new());
    assert!(client.finished());
}

#[test]
fn gitlab_names_the_missing_scope() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://gitlab.com/api/v4/projects/ada%2Fengine",
        json(
            403,
            r#"{"error":"insufficient_scope","error_description":"The request requires higher privileges than provided by the access token.","scope":"api read_api"}"#,
        ),
    )]);
    let gitlab = GitLab::new(&client);
    assert_eq!(
        block_on(gitlab.repository("t", "ada/engine")),
        Err(Error::MissingScope {
            host: "gitlab.com".into(),
            scopes: vec!["api".into(), "read_api".into()],
        })
    );
}

#[test]
fn bitbucket_reads_scopes_from_headers_and_names_missing_ones() {
    let user = r#"{"username":"ada","display_name":"Ada","links":{}}"#;
    let api_token = BitbucketCredential::ApiToken {
        email: "ada@example.com".into(),
        token: "t".into(),
    }
    .encode();
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            with_header(
                json(200, user),
                "X-OAuth-Scopes",
                "read:repository:bitbucket, write:pullrequest:bitbucket",
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            with_header(
                with_header(json(200, user), "X-OAuth-Scopes", "repository:write"),
                "X-Credential-Type",
                "repo_access_token",
            ),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(200, user),
        ),
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/repositories/ada/engine",
            json(
                403,
                r#"{"type":"error","error":{"message":"Your credentials lack one or more required privilege scopes.","detail":{"granted":["account"],"required":["repository"]}}}"#,
            ),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    let info = block_on(bitbucket.token_info(&api_token)).unwrap();
    assert_eq!(info.kind, TokenKind::ApiToken);
    assert_eq!(info.expiry, Expiry::Unknown);
    // Writing pull requests covers writing the repository.
    assert_eq!(scopes(&info), ["read:pipeline:bitbucket"]);

    let access = block_on(bitbucket.token_info("x")).unwrap();
    assert_eq!(access.kind, TokenKind::AccessToken);
    assert_eq!(scopes(&access), ["pullrequest:write", "pipeline"]);

    let silent = block_on(bitbucket.token_info("x")).unwrap();
    assert_eq!(silent.scopes, None);
    assert_eq!(scopes(&silent), Vec::<String>::new());
    assert!(silent.note.is_some());

    assert_eq!(
        block_on(bitbucket.repository("x", "ada/engine")),
        Err(Error::MissingScope {
            host: "bitbucket.org".into(),
            scopes: vec!["repository".into()],
        })
    );
    assert!(client.finished());
}

#[test]
fn gitea_and_azure_report_unknown_but_gitea_names_a_missing_scope() {
    let client = Recorded::new(vec![(
        Method::Get,
        "https://codeberg.org/api/v1/repos/ada/engine",
        json(
            403,
            r#"{"message":"token does not have at least one of required scope(s), required=[read:repository], token scope=read:user"}"#,
        ),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    let info = block_on(gitea.token_info("t")).unwrap();
    assert_eq!(info.kind, TokenKind::Unknown);
    assert_eq!(info.scopes, None);
    assert_eq!(info.expiry, Expiry::Unknown);
    assert!(info.note.unwrap().contains("Forgejo"));
    assert_eq!(
        block_on(gitea.repository("t", "ada/engine")),
        Err(Error::MissingScope {
            host: "codeberg.org".into(),
            scopes: vec!["read:repository".into()],
        })
    );

    let azure = AzureDevOps::new(&client, "dev.azure.com/fabrikam");
    let info = block_on(azure.token_info("t")).unwrap();
    assert_eq!(info.scopes, None);
    assert!(info.note.unwrap().starts_with("Azure DevOps"));
    // Neither asked the host anything.
    assert!(client.finished());
}

#[test]
fn github_doesnt_call_a_rate_limit_or_a_public_repo_refusal_a_missing_scope() {
    let scoped = |response, granted: &str, accepted: &str| {
        with_header(
            with_header(response, "X-OAuth-Scopes", granted),
            "X-Accepted-OAuth-Scopes",
            accepted,
        )
    };
    let client = Recorded::new(vec![
        // A secondary rate limit: requests left, and when to retry.
        (
            Method::Get,
            "https://api.github.com/repos/acme/engine",
            with_header(
                with_header(
                    scoped(
                        json(
                            403,
                            r#"{"message":"You have exceeded a secondary rate limit. Please wait a few minutes before you try again."}"#,
                        ),
                        "read:org",
                        "repo",
                    ),
                    "Retry-After",
                    "60",
                ),
                "X-RateLimit-Remaining",
                "4990",
            ),
        ),
        // `public_repo` is enough on a public repository, though GitHub
        // names `repo`: the refusal is about something else.
        (
            Method::Get,
            "https://api.github.com/repos/acme/web",
            scoped(
                json(
                    403,
                    r#"{"message":"Must have admin rights to Repository."}"#,
                ),
                "public_repo",
                "repo",
            ),
        ),
        // A fine-grained token's empty scopes header isn't "no scopes".
        (
            Method::Get,
            "https://api.github.com/user",
            with_header(json(200, USER), "X-OAuth-Scopes", ""),
        ),
        // A sign-in with Bonsai's scopes has nothing to add; `user` lists
        // organizations as `read:org` does.
        (
            Method::Get,
            "https://api.github.com/user",
            with_header(json(200, USER), "X-OAuth-Scopes", "repo, read:org"),
        ),
        (
            Method::Get,
            "https://api.github.com/user",
            with_header(json(200, USER), "X-OAuth-Scopes", "repo, user, workflow"),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(matches!(
        block_on(github.repository("t", "acme/engine")),
        Err(Error::RateLimited(_, Some(_)))
    ));
    assert_eq!(
        block_on(github.repository("t", "acme/web")),
        Err(Error::Rejected(
            "Must have admin rights to Repository.".into()
        ))
    );
    let fine = block_on(github.token_info("github_pat_abc")).unwrap();
    assert_eq!(fine.scopes, None);
    assert_eq!(scopes(&fine), Vec::<String>::new());
    let signed_in = block_on(github.token_info("gho_abc")).unwrap();
    assert_eq!(scopes(&signed_in), Vec::<String>::new());
    let classic = block_on(github.token_info("ghp_abc")).unwrap();
    assert_eq!(
        scopes(&classic),
        ["write:public_key", "write:ssh_signing_key"]
    );
    assert!(client.finished());
}
