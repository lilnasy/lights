//! The home's light slugs, for the CLI: from the running daemon's status,
//! else from `home.json` when no daemon answers.

use lights_core::control::{Request, Response};
use lights_core::home::Home;

use crate::change;
use crate::client;
use crate::paths::Paths;

/// The home's slugs, in display order, or why none are known.
pub fn known(paths: &Paths) -> Result<Vec<String>, String> {
    if let Ok(Response::Status { lights, .. }) = client::try_ask(&paths.socket(), &Request::Status)
    {
        return Ok(lights.into_iter().map(|light| light.light).collect());
    }
    let home = Home::load(&paths.home()).map_err(|e| e.to_string())?;
    Ok(slugs(&home))
}

/// The slugs of `home`, in display order.
pub fn slugs(home: &Home) -> Vec<String> {
    home.lights()
        .iter()
        .map(|light| light.id().to_string())
        .collect()
}

/// The `lights:` line of `lights help`.
pub fn listing(known: Result<Vec<String>, String>) -> String {
    match known {
        Ok(slugs) if !slugs.is_empty() => slugs.join(", "),
        Ok(_) => "(the home has no lights)".into(),
        Err(why) => format!("(unknown: {why})"),
    }
}

/// Why `slug` is not a light of the home, if the home's lights are known
/// and it is not among them. When they are not known, the daemon decides.
pub fn unknown(known: Result<Vec<String>, String>, slug: &str) -> Option<String> {
    let slugs = known.ok()?;
    let found = slugs.iter().any(|known| known == slug);
    (!found).then(|| change::unknown(slug, slugs.iter().map(String::as_str)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Vec<String> {
        slugs(&crate::example::home())
    }

    #[test]
    fn help_lists_the_home_or_says_why_not() {
        assert_eq!(
            listing(Ok(example())),
            "reading-lamp, desk-lamp, hall-light"
        );
        assert_eq!(listing(Ok(Vec::new())), "(the home has no lights)");
        assert_eq!(
            listing(Err("cannot read /state/home.json: gone".into())),
            "(unknown: cannot read /state/home.json: gone)"
        );
    }

    #[test]
    fn unknown_slugs_list_the_valid_ones() {
        assert_eq!(unknown(Ok(example()), "desk-lamp"), None);
        assert_eq!(
            unknown(Ok(example()), "attic").as_deref(),
            Some("unknown light attic; valid: reading-lamp, desk-lamp, hall-light")
        );
        assert_eq!(unknown(Err("no home".into()), "attic"), None);
    }
}
