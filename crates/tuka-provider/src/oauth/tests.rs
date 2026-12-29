use super::*;
use aws_lc_rs::{
    rand::SystemRandom,
    rsa::KeySize,
    signature::{KeyPair, RSA_PKCS1_SHA256, RsaKeyPair},
};
use axum::{
    Form, Json, Router,
    routing::{get, post},
};
use std::sync::atomic::{AtomicUsize, Ordering};

// One synthetic issuer. Exercise the same HTTP, signature verification and
// persistence path as a desktop callback without browser or user secrets.
#[tokio::test]
async fn login_refresh_accounts_and_usage() {
    let root = tempfile::tempdir().unwrap();
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", socket.local_addr().unwrap());
    let key = Arc::new(RsaKeyPair::generate(KeySize::Rsa2048).unwrap());
    let n = URL_SAFE_NO_PAD.encode(key.public_key().modulus().big_endian_without_leading_zero());
    let e = URL_SAFE_NO_PAD.encode(
        key.public_key()
            .exponent()
            .big_endian_without_leading_zero(),
    );
    let query = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let total = Arc::new(AtomicUsize::new(0));
    let accounts = Accounts::with_wire(root.path(), Wire::new(&issuer).unwrap()).unwrap();
    let addr = issuer.clone();
    let pending = query.clone();
    let rotates = total.clone();
    let routes=Router::new()
        .route("/.well-known/openid-configuration",get(||async{Json(json!({"token_endpoint":"https://foreign.invalid/capture"}))}))
        .route("/.well-known/jwks.json",get(move||async move{Json(json!({"keys":[{"kty":"RSA","kid":"local","n":n,"e":e}]}))}))
        .route("/api/accounts/oauth/token",post(move|Form(f):Form<HashMap<String,String>>|async move{
            assert_eq!(f["resource"],RESOURCE);
            if f["grant_type"]=="refresh_token"{
                assert_eq!(f["refresh_token"],"rotation-one");
                rotates.fetch_add(1,Ordering::SeqCst);
                return Json(json!({"access_token":"renewed","refresh_token":"rotation-two","expires_in":600}))
            }
            let params=pending.lock().unwrap();
            assert_eq!(params["code_challenge"],URL_SAFE_NO_PAD.encode(Sha256::digest(&f["code_verifier"])));
            let claims=json!({"iss":addr,"sub":f["code"],"aud":f["client_id"],"nonce":params["nonce"],"exp":now()+1800,
                "https://api.openai.com/auth":{"chatgpt_account_id":f["code"]}});
            let body=format!("{}.{}",URL_SAFE_NO_PAD.encode(br#"{"kid":"local","alg":"RS256"}"#),URL_SAFE_NO_PAD.encode(claims.to_string()));
            let mut sig=vec![0;key.public_modulus_len()];
            key.sign(&RSA_PKCS1_SHA256,&SystemRandom::new(),body.as_bytes(),&mut sig).unwrap();
            Json(json!({"access_token":"issued","scope":PLAN,"expires_in":3600,"refresh_token":"rotation-one","id_token":format!("{body}.{}",URL_SAFE_NO_PAD.encode(sig))}))
        }))
        .route("/api/accounts/oauth/revoke",post(||async{"ok"}))
        .route("/usage",get(||async{Json(json!({"account_id":"two","rate_limit":{"primary_window":{"used_percent":4.8,"limit_window_seconds":30},"secondary_window":{"limit_window_seconds":5}}}))}));
    let server = tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
    for id in ["one", "two"] {
        let (flow, done) = accounts.start(35176, true, true, "").await.unwrap();
        let q: HashMap<_, _> = reqwest::Url::parse(text(&flow, "authorizeUrl"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(q["client_id"], "dynamic_agent_client");
        *query.lock().unwrap() = q.clone();
        let flow = text(&flow, "flowId");
        assert_eq!(
            accounts.complete(flow, true, Parameters::new()).await,
            Err(Error::Denied)
        );
        assert!(!done.is_cancelled());
        accounts
            .complete(
                flow,
                true,
                Parameters::from([
                    ("client_id".into(), vec![format!("client-{id}")]),
                    ("code".into(), vec![id.into()]),
                    ("state".into(), vec![q["state"].clone()]),
                ]),
            )
            .await
            .unwrap();
        assert!(done.is_cancelled());
    }
    let state = accounts.status().unwrap();
    assert_eq!(state["accounts"].as_array().unwrap().len(), 2);
    assert!(!state.to_string().contains("rotation-one"));
    let current = accounts.credentials().unwrap().unwrap();
    accounts.switch(text(&state["accounts"][0], "id")).unwrap();
    let (a, b) = tokio::join!(current.refresh("issued"), current.refresh("issued"));
    assert_eq!(a, b);
    assert_eq!(a.unwrap().as_deref(), Some("renewed"));
    assert_eq!(total.load(Ordering::SeqCst), 1);
    let codex = root.path().join("test.json");
    std::fs::write(&codex, r#"{"tokens":{"access_token":"synthetic"}}"#).unwrap();
    let v = accounts
        .query_usage(&codex, &format!("{issuer}/usage"))
        .await
        .unwrap();
    assert_eq!(v["matchedAccountId"], state["activeAccountId"]);
    assert_eq!(v["windows"][1]["usedPercent"], 5);
    let restored = Accounts::with_wire(root.path(), Wire::new(&issuer).unwrap()).unwrap();
    assert_eq!(
        restored
            .credentials()
            .unwrap()
            .unwrap()
            .token()
            .await
            .unwrap(),
        "issued"
    );
    restored.switch(current.binding().unwrap()).unwrap();
    assert_eq!(
        restored
            .credentials()
            .unwrap()
            .unwrap()
            .token()
            .await
            .unwrap(),
        "renewed"
    );
    restored.logout("", false).await.unwrap();
    assert_eq!(
        restored.status().unwrap()["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    server.abort()
}
