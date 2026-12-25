//! How long a connection takes to notice that its tunnel went silent, on a paused clock.

use std::net::Ipv4Addr;

use tokio::io::AsyncWriteExt;

use super::*;

const DEVICE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
const SERVER: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);

/// How often the stacks are polled, as the drivers do.
const TICK: Duration = Duration::from_millis(50);

/// Two stacks, and the path between them.
struct Path {
    device: Arc<Shared>,
    server: Arc<Shared>,
    /// Time a packet takes one way.
    delay: Duration,
    /// Drops every packet.
    cut: bool,
    /// Packets on their way, and when they arrive where.
    flying: Vec<(tokio::time::Instant, Arc<Shared>, Vec<u8>)>,
}

impl Path {
    /// A path, and the two ends of an open connection over it.
    async fn open() -> (Self, TcpStream, TcpStream) {
        let stack = |address: Ipv4Addr| Shared::new(&[IpCidr::new(address.into(), 24)]);
        let mut path = Self {
            device: stack(DEVICE),
            server: stack(SERVER),
            delay: TICK,
            cut: false,
            flying: Vec::new(),
        };
        let remote = SocketAddr::new(SERVER.into(), 7447);
        path.server.listen(remote);
        let device = Arc::clone(&path.device);
        let connecting = tokio::spawn(async move { device.connect(remote).await });
        tokio::task::yield_now().await;
        path.run(Duration::from_secs(1)).await;
        let near = connecting.await.unwrap().unwrap();
        let (far, _) = path.server.accepted().remove(0);
        (path, near, far)
    }

    fn poll(&mut self) {
        let now = tokio::time::Instant::now();
        let (arrived, flying) = std::mem::take(&mut self.flying)
            .into_iter()
            .partition(|(at, ..)| *at <= now);
        self.flying = flying;
        for (_, to, packet) in arrived {
            to.lock().receive(packet);
        }
        for (from, to) in [(&self.device, &self.server), (&self.server, &self.device)] {
            for packet in from.lock().poll().0 {
                if !self.cut {
                    self.flying.push((now + self.delay, Arc::clone(to), packet));
                }
            }
        }
    }

    async fn run(&mut self, time: Duration) {
        let end = tokio::time::Instant::now() + time;
        while tokio::time::Instant::now() < end {
            self.poll();
            tokio::time::advance(TICK).await;
        }
    }
}

fn open(stream: &TcpStream) -> bool {
    stream.socket(|socket| socket.state()) == tcp::State::Established
}

#[tokio::test(start_paused = true)]
async fn a_write_near_the_limit_does_not_start_the_silence_again() {
    // The last is written after the limit passed and before the stack was polled again.
    for (silent, late) in [(10_000, 0), (14_500, 0), (14_500, 1_000)] {
        let (mut path, mut near, _far) = Path::open().await;
        near.write_all(b"ping").await.unwrap();
        path.run(Duration::from_millis(200)).await;

        path.cut = true;
        let cut = tokio::time::Instant::now();
        path.run(Duration::from_millis(silent)).await;
        assert!(open(&near), "ended before the limit");
        tokio::time::advance(Duration::from_millis(late)).await;
        near.write_all(b"ping").await.unwrap();
        let written = tokio::time::Instant::now();
        while open(&near) {
            path.run(TICK).await;
        }
        let noticed = cut.elapsed();
        assert!(noticed <= Duration::from_secs(21), "{noticed:?}");
        let waited = written.elapsed();
        assert!(waited >= Duration::from_secs(5), "{waited:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_answer_to_a_write_keeps_an_idle_connection_open() {
    let (mut path, mut near, _far) = Path::open().await;
    path.delay = Duration::from_secs(4);
    path.run(Duration::from_secs(60)).await;
    // Whenever in the time between two probes it is written.
    for wait in (8_500..18_500).step_by(500) {
        near.write_all(b"ping").await.unwrap();
        path.run(Duration::from_millis(wait)).await;
        assert!(open(&near));
    }
}

#[tokio::test(start_paused = true)]
async fn a_tunnel_that_comes_back_in_time_gives_the_connection_its_whole_limit_again() {
    let (mut path, mut near, _far) = Path::open().await;
    path.cut = true;
    path.run(Duration::from_secs(11)).await;
    near.write_all(b"ping").await.unwrap();
    path.run(Duration::from_secs(1)).await;
    path.cut = false;
    path.run(Duration::from_secs(3)).await;
    assert!(open(&near));

    path.cut = true;
    path.run(Duration::from_secs(9)).await;
    assert!(open(&near), "the write's shorter limit outlived its answer");
}

#[tokio::test(start_paused = true)]
async fn a_write_after_the_stack_was_suspended_gets_the_whole_limit() {
    // Written before the stack is polled again, and after.
    for (suspended, polled) in [(12, false), (12, true), (17, false), (60, false)] {
        let (mut path, mut near, _far) = Path::open().await;
        tokio::time::advance(Duration::from_secs(suspended)).await;
        path.cut = true;
        if polled {
            path.run(TICK).await;
        }
        near.write_all(b"ping").await.unwrap();
        path.run(Duration::from_secs(14)).await;
        assert!(open(&near), "after {suspended} s, polled: {polled}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_the_suspension_interrupts_gets_the_whole_limit() {
    let (mut path, mut near, _far) = Path::open().await;
    path.run(Duration::from_secs(3)).await;
    near.write_all(b"ping").await.unwrap();
    // The write reaches the server, which hears from the device, but no answer is back yet.
    path.run(TICK * 2).await;
    path.flying.clear();
    tokio::time::advance(Duration::from_secs(13)).await;
    path.run(Duration::from_secs(5)).await;
    assert!(open(&near));
}

#[tokio::test(start_paused = true)]
async fn a_tunnel_silent_since_a_suspension_is_noticed_in_time_after_a_write() {
    let (mut path, mut near, _far) = Path::open().await;
    tokio::time::advance(Duration::from_secs(6)).await;
    path.cut = true;
    let resumed = tokio::time::Instant::now();
    path.run(Duration::from_secs(7)).await;
    near.write_all(b"ping").await.unwrap();
    while open(&near) {
        path.run(TICK).await;
    }
    let noticed = resumed.elapsed();
    assert!(noticed <= Duration::from_secs(21), "{noticed:?}");
}
