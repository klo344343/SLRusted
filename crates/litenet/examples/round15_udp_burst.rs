//! Loopback burst benchmark shared by the Round 1 and Round 1.5 snapshots.
//!
//! Invalid protocol requests receive a one-byte rejection. The workload checks
//! every response; it measures the UDP poll path, not authenticated gameplay.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use litenet::packet::{Packet, Property};
use litenet::{Config, Limits, UdpHost};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    const ROUNDS: usize = 100;
    const BURST: usize = 64;
    let mut host = UdpHost::bind(
        "127.0.0.1:0".parse()?,
        Config {
            limits: Limits {
                max_receive_per_poll: 32,
                ..Limits::default()
            },
            ..Config::default()
        },
    )?;
    let sender = UdpSocket::bind("127.0.0.1:0")?;
    sender.set_nonblocking(true)?;
    let packet = Packet::new(Property::ConnectRequest, 0);
    let mut timings = Vec::new();
    let mut messages = 0usize;
    let mut bytes = 0usize;
    let mut checksum = 0xcbf29ce484222325u64;
    for _ in 0..ROUNDS {
        for _ in 0..BURST {
            sender.send_to(&packet.0, host.local_addr()?)?;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut received = 0;
        let mut buffer = [0u8; 64];
        while received < BURST {
            if Instant::now() >= deadline {
                return Err(format!("timeout: received {received}/{BURST} replies").into());
            }
            let start = Instant::now();
            host.poll()?;
            timings.push(start.elapsed().as_nanos().min(u64::MAX as u128) as u64);
            loop {
                match sender.recv_from(&mut buffer) {
                    Ok((size, _)) => {
                        if buffer[..size] != [Property::InvalidProtocol as u8] {
                            return Err("unexpected response".into());
                        }
                        received += 1;
                        messages += 1;
                        bytes += size;
                        for byte in &buffer[..size] {
                            checksum = (checksum ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    timings.sort_unstable();
    let percentile = |p: usize| timings[(timings.len() * p).div_ceil(100) - 1];
    println!(
        "burst={BURST} rounds={ROUNDS} polls={} p50_ns={} p95_ns={} p99_ns={} max_ns={} messages={messages} bytes={bytes} checksum={checksum:016x}",
        timings.len(),
        percentile(50),
        percentile(95),
        percentile(99),
        timings[timings.len() - 1]
    );
    Ok(())
}
