//! Scripted replies over the CLI's normal local IPC transport.
use serde_json::{json, Value};
use tamma_core::{Capabilities, PROTOCOL_VERSION};
use tammad::{
    ipc::{codec::encode_json, transport::Listener},
    lock::{InstanceLock, PidInfo},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub type Call<'a> = (&'a str, Value, Result<Value, Value>);

pub async fn run(args: &[&str], calls: Vec<Call<'_>>) -> (i32, String) {
    let out = with_server(args.contains(&"unattended"), calls, |root| async move {
        crate::common::tamma_async(root.path(), args).await
    })
    .await;
    (
        crate::common::code(&out),
        String::from_utf8(out.stdout).unwrap(),
    )
}

pub async fn with_server<F, T>(
    unattended: bool,
    calls: Vec<Call<'_>>,
    client: impl FnOnce(tamma_core::StateRoot) -> F,
) -> T
where
    F: std::future::Future<Output = T>,
{
    let dir = tempfile::Builder::new().prefix("tc").tempdir().unwrap();
    if unattended {
        tamma_core::unattended::init(Some(dir.path())).unwrap();
    }
    let root = tamma_core::StateRoot::open(dir.path()).unwrap();
    let mut lock = InstanceLock::acquire(&root).unwrap();
    let mut listener = Listener::bind(&root).unwrap();
    lock.publish(&PidInfo {
        pid: std::process::id(),
        version: "1".into(),
        protocol: PROTOCOL_VERSION,
        endpoint: listener.endpoint().into(),
        store_id: "fixture".into(),
        started_at: "fixture".into(),
    })
    .unwrap();
    let serve = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut capabilities = Capabilities::server();
        capabilities.features.extend(
            [
                "providers",
                "threads",
                "lawh",
                "brain",
                "config",
                "workflows",
                "saqr",
                "storage",
            ]
            .map(str::to_owned),
        );
        let hello = json!({"protocol":PROTOCOL_VERSION,"server":{"name":"fixture","version":"1"},
            "encoding":"json","capabilities":capabilities,"store_id":"fixture","head":"0"});
        let handshake = std::iter::once(("daemon.hello", json!({}), Ok(hello)));
        for (name, params, data) in handshake.chain(calls) {
            let size = stream.read_u32().await.unwrap() as usize;
            assert!((2..65536).contains(&size));
            let mut frame = vec![0; size];
            stream.read_exact(&mut frame).await.unwrap();
            let req: Value = serde_json::from_slice(&frame[1..]).unwrap();
            assert!(req["method"] == name, "expected RPC {name}");
            for (field, value) in params.as_object().unwrap() {
                assert!(&req["params"][field] == value, "argument {field} of {name}");
            }
            let mut response = json!({"jsonrpc":"2.0","id":req["id"]});
            match data {
                Ok(result) => response["result"] = result,
                Err(error) => response["error"] = error,
            }
            let bytes = encode_json(&serde_json::to_vec(&response).unwrap()).unwrap();
            stream.write_all(&bytes).await.unwrap();
        }
    };
    let (out, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        tokio::join!(client(root), serve)
    })
    .await
    .unwrap();
    listener.cleanup();
    out
}
