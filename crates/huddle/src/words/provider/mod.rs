pub mod browser;
pub mod checklist;
pub mod finish;
pub mod guide;
pub mod key;
pub mod key_page;
pub mod key_page_launch;
pub mod masked;
pub mod models;
pub mod ready_note;
pub mod remove;
pub mod setup;
pub mod usage;

use std::io::Write;

use huddle_catalog::providers::provider_by_id;
use huddle_config::env::Env;

use super::home;

/// `huddle provider [<p> [<word> ...]]`. The env is made once by `main` and passed down.
pub fn run(args: &[String], env: &Env) -> i32 {
    let Some((name, rest)) = args.split_first() else {
        return home::run_providers(env);
    };
    let Some(provider) = provider_by_id(name) else {
        return home::run_unknown_provider(env, name);
    };
    let Some((word, rest)) = rest.split_first() else {
        return guide::run(provider, env);
    };
    match word.as_str() {
        "key" if rest.is_empty() => key::run(provider, env),
        "key-page" if rest.is_empty() => key_page::run(provider, env),
        "setup" => setup::run(provider, env),
        "remove" => remove::run(provider, env),
        "models" => models::run(provider, rest, env, models::Terminal::now()),
        "usage" => usage::run(provider, env),
        _ => unknown_action(provider.id),
    }
}

/// An action huddle does not know, or `key` with an argument. The argument is never printed,
/// since it may be a key.
fn unknown_action(provider: &str) -> i32 {
    let _ = write!(
        std::io::stderr(),
        "huddle provider {provider}: unknown action (not shown, in case it is a key).
huddle never takes a key on the command line.

  huddle provider {provider}          set {provider} up; asks for the key, hidden
  huddle provider {provider} models   list and pick models
  huddle provider {provider} usage    tokens and cost
  huddle provider {provider} remove   turn {provider} off

If you pasted a key, delete that line from your shell history.
"
    );
    2
}
