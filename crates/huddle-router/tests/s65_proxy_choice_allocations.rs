//! S65: choosing an upstream call's proxy reads the fixed environment without building strings:
//! nothing is allocated except one parse of the proxy a request rides.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use huddle_config::env::Env;
use huddle_router::upstream::{no_proxy, proxy_for};
use hyper::Uri;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNT.with(|count| count.set(count.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNT.with(|count| count.set(count.get() + 1));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The allocations `run` makes on this thread.
fn allocations<T>(run: impl FnOnce() -> T) -> (usize, T) {
    COUNT.with(|count| count.set(0));
    let out = run();
    (COUNT.with(Cell::get), out)
}

fn target() -> Uri {
    "https://api.anthropic.com/v1/messages"
        .parse()
        .expect("uri")
}

#[test]
fn s65_no_proxy_set_allocates_nothing() {
    let env = Env::with(&[("HOME", "/nowhere")]);
    let url = target();
    let (count, proxy) = allocations(|| proxy_for(&url, &env));
    assert_eq!(proxy, None);
    assert_eq!(count, 0, "choosing no proxy allocated");
}

#[test]
fn s65_an_exempt_host_allocates_nothing() {
    let env = Env::with(&[
        ("HTTPS_PROXY", "http://proxy.corp:3128"),
        ("NO_PROXY", "localhost, .Example.Org, *.ANTHROPIC.com"),
    ]);
    let url = target();
    let (count, proxy) = allocations(|| proxy_for(&url, &env));
    assert_eq!(proxy, None);
    assert_eq!(count, 0, "an exempt host allocated");
    let (count, exempt) = allocations(|| no_proxy("API.Example.org", 443, &env));
    assert!(exempt);
    assert_eq!(count, 0, "matching an entry in another case allocated");
}

#[test]
fn s65_a_proxied_host_parses_its_proxy_once() {
    let env = Env::with(&[
        ("https_proxy", "http://proxy.corp:3128"),
        ("NO_PROXY", "localhost,.corp"),
    ]);
    let url = target();
    let (count, proxy) = allocations(|| proxy_for(&url, &env));
    let proxy = proxy.expect("the proxy");
    assert_eq!((proxy.host.as_str(), proxy.port), ("proxy.corp", 3128));
    // One parse of the value (its bytes and its authority) and the target's host string.
    assert_eq!(
        count, 3,
        "the proxy value is parsed once, nothing else allocated"
    );
}
