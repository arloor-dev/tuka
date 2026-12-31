use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::fs;
use tuka_runtime::{
    Change, Entry, Finish, Journal,
    message::{Content, Message, Role},
    user_message,
};

#[test]
fn exact_markdown_destinations_only() {
    for text in [
        "![a](~/Downloads/a b.png)",
        "![a](<~/Downloads/a b.png>)",
        "[a](~/Downloads/a%20b.png)",
        "![a][shot]\n\n[shot]: ~/Downloads/a%20b.png",
    ] {
        assert!(links_file(text, "~/Downloads/a b.png"));
    }
    assert!(links_file(
        "![a](file:///tmp/a%2520b.png)",
        "/tmp/a%20b.png"
    ));
    assert!(!links_file("![not an image](/tmp/a.txt)", "/tmp/a.txt"));
    assert!(links_file("[document](/tmp/a.txt)", "/tmp/a.txt"));
    for text in [
        "/tmp/a.png",
        "`![a](/tmp/a.png)`",
        "```\n![a](/tmp/a.png)\n```",
        "![a](/tmp/a.png.old)",
        "![/tmp/a.png](https://example.org/tmp/a.png)",
        "[a](/tmp/a.png?other)",
    ] {
        assert!(!links_file(text, "/tmp/a.png"), "{text}");
    }
}

#[test]
fn independent_home_file_and_protected_components() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let sources = Sources {
        desktop: true,
        home: Some(home.clone()),
        denied: vec![home.join("profile")],
        ..Default::default()
    };
    for folder in [
        "Downloads",
        "profile",
        ".aws",
        ".ssh",
        ".docker",
        "Keychains",
        ".git",
    ] {
        fs::create_dir(home.join(folder)).unwrap();
        fs::write(home.join(folder).join("note.txt"), "test").unwrap();
    }
    assert_eq!(
        sources.referenced_file("~/Downloads/note.txt").unwrap().1,
        b"test"
    );
    for name in [
        ".env.local.txt",
        "credentials.txt",
        "app.command",
        "fake.png",
        "fake.pdf",
    ] {
        fs::write(home.join(name), "test").unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(home.join("Downloads"), home.join("link")).unwrap();
        std::os::unix::fs::symlink(home.join("Downloads/note.txt"), home.join("link.txt")).unwrap();
    }
    for path in [
        "~/profile/note.txt",
        "~/.ssh/note.txt",
        "~/.aws/note.txt",
        "~/.docker/note.txt",
        "~/Keychains/note.txt",
        "~/.git/note.txt",
        "~/.env.local.txt",
        "~/credentials.txt",
        "~/app.command",
        "~/fake.png",
        "~/fake.pdf",
        "~/link/note.txt",
        "~/link.txt",
        "~/Downloads/../Downloads/note.txt",
        "//server/file.txt",
        "~//etc/file.txt",
    ] {
        assert!(
            matches!(sources.referenced_file(path), Err(Error::Denied)),
            "{path}"
        );
    }
}

#[tokio::test]
async fn android_bearer_preview_is_scoped_to_assistant_links() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let data = root.join("data");
    fs::create_dir(&data).unwrap();
    let store = Store::desktop(
        &data,
        &tuka_store::desktop::Credentials::new(None, "", "").unwrap(),
    )
    .unwrap();
    let mut cfg = settings::Settings::load(&data, Some(root.join("project")), None).unwrap();
    let token = crate::remote::token().unwrap();
    cfg.file["remoteAccess"] = json!({"enabled":true,"addr":"127.0.0.1:0","token":token});
    fs::write(data.join("config.json"), cfg.file.to_string()).unwrap();
    let host = Host::desktop(Arc::new(store), cfg, &crate::remote::token().unwrap()).unwrap();
    host.start_remote().await.unwrap();
    let status = host.remote.status();
    let addr = status["boundAddr"].as_str().unwrap();
    let url = format!("http://{addr}/api/chat/workspace/file");
    let c = reqwest::Client::builder().no_proxy().build().unwrap();
    let png = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap();
    let path = |name: &str| {
        root.join(name)
            .to_str()
            .unwrap()
            .trim_start_matches(r"\\?\")
            .to_owned()
    };
    for name in [
        "a b.png",
        "user.png",
        "unlinked.png",
        "data/private.png",
        "project/inside.png",
    ] {
        fs::write(root.join(name), &png).unwrap();
    }
    fs::write(root.join("note.txt"), "document").unwrap();
    let queue = host
        .runs
        .queue
        .clone()
        .with_fallback_roots(&host.local.sources.roots);
    let input = format!("![user]({})", path("user.png"));
    let submit = || {
        queue
            .submit("", Command::fresh("submit"), json!({"message":input}))
            .unwrap()
            .session_id
    };
    let sid = submit();
    let other = submit();
    let scope = queue.scope(&sid);
    let flight = queue.claim(&sid).unwrap().unwrap();
    let append = |revision, id: &str, change| {
        host.store
            .append(
                &scope,
                &Entry {
                    scope: scope.clone(),
                    run: flight.run.clone(),
                    id: id.into(),
                    revision,
                    time_ms: 42,
                    inherited_from: None,
                    change,
                },
            )
            .unwrap()
    };
    append(
        1,
        "input",
        Change::User {
            model: "mock".into(),
            message: user_message(&input),
            prefix: "p".into(),
            declarations: "d".into(),
            origin: Default::default(),
            frozen: None,
            snapshots: vec![],
        },
    );
    let text = format!(
        "![image](<{}>)\n\n[document](<{}>)\n\n![private](<{}>)",
        path("a b.png"),
        path("note.txt"),
        path("data/private.png")
    );
    append(
        2,
        "model",
        Change::Model {
            message: Message {
                role: Role::Assistant,
                blocks: vec![Content::Text(text).into()],
            },
            context: vec![],
            usage: Default::default(),
            finish: Finish::Answer,
        },
    );
    let mut fork = Command::fresh("fork");
    fork.history_epoch = queue.lane(&sid).unwrap().epoch;
    let (branch, _) = queue.fork(&sid, fork, "side").unwrap();
    assert_eq!(queue.inherited(&branch).unwrap().unwrap().boundary, 2);
    let get = |session: &str, name: &str| {
        c.get(&url)
            .query(&[("sessionId", session), ("path", &path(name))])
    };
    for width in [0, 960] {
        let r = get(&sid, "a b.png")
            .bearer_auth(&token)
            .query(&[("w", width)])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()["content-type"], "image/png");
        assert_eq!(r.bytes().await.unwrap(), png);
    }
    assert_eq!(
        get(&sid, "note.txt")
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "document"
    );
    assert_eq!(
        get(&other, "project/inside.png")
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    for (session, name) in [
        (other.as_str(), "a b.png"),
        (branch.as_str(), "a b.png"),
        ("", "a b.png"),
        (&sid, "user.png"),
        (&sid, "unlinked.png"),
        (&sid, "data/private.png"),
    ] {
        assert_eq!(
            get(session, name)
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN,
            "{name}"
        );
    }
    assert_eq!(
        get(&sid, "a b.png").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&sid, "a b.png")
            .query(&[("token", &token)])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    host.shutdown().await.unwrap();
}
