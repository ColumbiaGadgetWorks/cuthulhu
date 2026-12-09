// SPDX-License-Identifier: GPL-3.0-or-later
//! Streams a G-code file to a GRBL device the way LightBurn does — character counting against
//! GRBL's 128-byte buffer, `?` now and then — and prints everything the device answers. For
//! trying `cuthulhu-grbld --dry-run` without LightBurn:
//!
//!   cargo run -p grbl-host --bin cuthulhu-grbld -- --listen 127.0.0.1:2323 --output cut.bin
//!   cargo run -p grbl-host --example grbl-send -- 127.0.0.1:2323 job.gc

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [addr, path] = args.as_slice() else {
        eprintln!("usage: grbl-send <host:port> <file.gc>");
        std::process::exit(2);
    };
    let program = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut stream = TcpStream::connect(addr).unwrap_or_else(|e| panic!("{addr}: {e}"));
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut read = move || {
        let mut s = String::new();
        if reader.read_line(&mut s).unwrap_or(0) == 0 { panic!("the device closed the connection"); }
        let s = s.trim_end().to_string();
        if !s.is_empty() { println!("< {s}"); }
        s
    };
    while !read().starts_with("Grbl") {}

    let mut in_flight: VecDeque<usize> = VecDeque::new();
    let mut errors = 0;
    let mut wait_ack = |in_flight: &mut VecDeque<usize>, errors: &mut usize| {
        let l = read();
        if l == "ok" || l.starts_with("error:") {
            in_flight.pop_front();
            if l != "ok" { *errors += 1; }
        }
    };
    for (n, line) in program.lines().enumerate() {
        let len = line.len() + 1;
        while in_flight.iter().sum::<usize>() + len > 128 { wait_ack(&mut in_flight, &mut errors); }
        stream.write_all(format!("{line}\n").as_bytes()).unwrap();
        println!("> {line}");
        in_flight.push_back(len);
        if n % 10 == 0 { stream.write_all(b"?").unwrap(); }
    }
    while !in_flight.is_empty() { wait_ack(&mut in_flight, &mut errors); }

    // Poll until the device is idle again, as LightBurn does at the end of a job.
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        stream.write_all(b"?").unwrap();
        let mut status = read();
        while !status.starts_with('<') { status = read(); }
        if status.starts_with("<Idle") || status.starts_with("<Alarm") || Instant::now() > deadline { break; }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!("{} line(s) sent, {errors} error(s)", program.lines().count());
}
