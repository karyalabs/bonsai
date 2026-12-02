//! Adding an SSH public key to the signed-in account.

mod recorded;

use bonsai_providers::{Bitbucket, Error, GitHub, GitLab, Gitea, KeyUse, Method, Provider};
use futures::executor::block_on;
use recorded::{Recorded, json};

const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAABAgMEBQYHCAkKCwwNDg8QERITFBUWFxgZGhscHR4f ada@example.com";

fn body(client: &Recorded) -> serde_json::Value {
    let requests = client.requests();
    serde_json::from_slice(&requests.last().unwrap().body).unwrap()
}

#[test]
fn github_adds_a_key_and_explains_a_missing_scope() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/user/keys",
            json(201, r#"{"id":1,"key":"ssh-ed25519 AAAA","title":"Bonsai"}"#),
        ),
        (
            Method::Post,
            "https://api.github.com/user/keys",
            json(404, r#"{"message":"Not Found"}"#),
        ),
    ]);
    let github = GitHub::new(&client);
    assert!(github.can_add_ssh_key());
    block_on(github.add_ssh_key("t", "Bonsai on Ada's Mac", KEY, KeyUse::SignIn)).unwrap();
    assert_eq!(
        body(&client),
        serde_json::json!({ "title": "Bonsai on Ada's Mac", "key": KEY })
    );
    let Err(Error::Rejected(message)) =
        block_on(github.add_ssh_key("t", "Bonsai", KEY, KeyUse::SignIn))
    else {
        panic!("a 404 should explain the scope");
    };
    assert!(message.contains("write:public_key"));
    assert!(client.finished());
}

#[test]
fn github_adds_a_signing_key_too_and_skips_one_already_there() {
    let client = Recorded::new(vec![
        (
            Method::Post,
            "https://api.github.com/user/keys",
            json(
                422,
                r#"{"message":"Validation Failed","errors":[{"resource":"PublicKey","code":"custom","field":"key","message":"key is already in use"}]}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.github.com/user/ssh_signing_keys",
            json(201, r#"{"id":2}"#),
        ),
    ]);
    let github = GitHub::new(&client);
    block_on(github.add_ssh_key("t", "Bonsai", KEY, KeyUse::SignInAndSigning)).unwrap();
    assert_eq!(body(&client)["key"], KEY);
    assert!(client.finished());
}

#[test]
fn gitlab_and_gitea_add_a_key() {
    let client = Recorded::new(vec![(
        Method::Post,
        "https://gitlab.com/api/v4/user/keys",
        json(201, r#"{"id":1}"#),
    )]);
    let gitlab = GitLab::new(&client);
    assert!(gitlab.can_add_ssh_key());
    block_on(gitlab.add_ssh_key("t", "Bonsai", KEY, KeyUse::SignIn)).unwrap();
    assert_eq!(body(&client)["key"], KEY);

    let client = Recorded::new(vec![(
        Method::Post,
        "https://codeberg.org/api/v1/user/keys",
        json(201, r#"{"id":1}"#),
    )]);
    let gitea = Gitea::new(&client, "codeberg.org");
    assert!(gitea.can_add_ssh_key());
    block_on(gitea.add_ssh_key("t", "Bonsai", KEY, KeyUse::SignIn)).unwrap();
    assert_eq!(body(&client)["title"], "Bonsai");
}

#[test]
fn bitbucket_adds_a_key_to_the_signed_in_user() {
    let client = Recorded::new(vec![
        (
            Method::Get,
            "https://api.bitbucket.org/2.0/user",
            json(
                200,
                r#"{"username":"ada","uuid":"{0b5a-77}","display_name":"Ada"}"#,
            ),
        ),
        (
            Method::Post,
            "https://api.bitbucket.org/2.0/users/%7B0b5a-77%7D/ssh-keys",
            json(201, r#"{"uuid":"{k-1}"}"#),
        ),
    ]);
    let bitbucket = Bitbucket::new(&client);
    assert!(bitbucket.can_add_ssh_key());
    block_on(bitbucket.add_ssh_key("t", "Bonsai", KEY, KeyUse::SignInAndSigning)).unwrap();
    assert_eq!(
        body(&client),
        serde_json::json!({ "key": KEY, "label": "Bonsai" })
    );
}
