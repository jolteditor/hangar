//! Checks that the web interface has these types too, in `web/src/types.ts`. After a change to them, this writes the file anew:
//!
//! ```sh
//! UPDATE=1 cargo test -p hangar-types
//! ```

use std::path::Path;
use std::{env, fs};

use hangar_types::api::*;
use hangar_types::*;
use ts_rs::{Config, TS};

fn declare<T: TS>(config: &Config) -> String {
    format!("{}export {}\n", T::docs().unwrap_or_default(), T::decl(config))
}

macro_rules! declare {
    ($config:expr, $($name:ty),* $(,)?) => { [$(declare::<$name>($config)),*] };
}

#[test]
fn the_web_interface_has_the_same_types() {
    // What is counted here is far from what JavaScript's numbers can't hold.
    let config = Config::new().with_large_int("number");
    let types = declare![
        &config,
        // What there is.
        Bay,
        Template,
        BayType,
        BayStatus,
        Size,
        Shared,
        Environment,
        EnvironmentStatus,
        Limits,
        // What requests take and answer.
        Failure,
        Event,
        Ways,
        GoTo,
        SignIn,
        Redeem,
        BrowserSignIn,
        Person,
        SignOut,
        ChangePassword,
        Everything,
        Changed,
        About,
        Sizes,
        BackupRules,
        NewBay,
        NewSize,
        Rebuild,
        NewPerson,
        ChangePerson,
        Team,
        NewTeam,
        ChangeTeam,
        BayLimits,
        Whom,
        SetTemplate,
        LimitsOf,
        OwnLimits,
        ChangeLimits,
        Code,
        Entry,
        Search,
        NewHost,
        Host,
        ChangeHost,
        Backup,
        Restore,
        MoveBay,
        OwnedBay,
        Used,
    ];
    let wanted = format!("// Made from crates/hangar-types by its test. See there.\n\n{}", types.join("\n"));
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/src/types.ts");
    if env::var_os("UPDATE").is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &wanted).unwrap();
    }
    let is_same = fs::read_to_string(&path).is_ok_and(|text| text == wanted);
    assert!(is_same, "The web interface has other types. Run: UPDATE=1 cargo test -p hangar-types");
}
