//! Pairing as the window does it.
use std::{net::SocketAddr, sync::Arc, time::Duration};
use usync_agent::{pair::{Pairing, Step}, Hub};
use usync_core::Home;

async fn pc(name: &str) -> (Arc<Hub>, Pairing, SocketAddr, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::open(Some(dir.path().into())).unwrap();
    let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let port = free();
    home.change_config(|c| (c.name, c.pair_port, c.port) = (name.into(), port, free())).unwrap();
    let hub = Hub::new(home).unwrap();
    hub.start().unwrap();
    (hub, Pairing::default(), SocketAddr::from(([127, 0, 0, 1], port)), dir)
}

async fn code(p: &Pairing) -> String {
    for _ in 0..200 {
        match p.view().0 {
            Step::Code { code } => return code,
            Step::Failed { error } => panic!("{error}"),
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    panic!("no code: {:?}", p.view().0)
}

#[tokio::test(flavor = "multi_thread")]
async fn both_users_confirm_the_same_code() {
    let ((a, pa, _, _da), (b, pb, addr, _db)) = (pc("A").await, pc("B").await);
    for accept in [false, true] {
        pa.start(&a, false);
        pb.start(&b, false);
        tokio::time::sleep(Duration::from_millis(300)).await;
        pa.connect(&a, vec![addr]);
        let (x, y) = (code(&pa).await, code(&pb).await);
        assert_eq!(x, y);
        pa.decide(true);
        pb.decide(accept);
        for _ in 0..100 {
            // Each PC notes the other one by itself, so one may be done earlier.
            if [&pa, &pb].iter().all(|p| matches!(p.view().0, Step::Done { .. } | Step::Failed { .. })) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(matches!(pa.view().0, Step::Done { ref name } if name == "B"), accept);
        assert_eq!(a.home.peers().unwrap().len(), accept as usize);
        assert_eq!(b.home.peers().unwrap().len(), accept as usize);
    }
}
