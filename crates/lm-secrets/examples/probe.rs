//! Prints the keyring capability as a single stable token, and exits 0.
//!
//! This exists so `packaging/keyring-matrix.sh` can assert the probe's answer
//! against sessions that really do and really do not have a Secret Service.
//! Without that, "absent on all nine matrix images" is indistinguishable from a
//! probe that returns `absent` unconditionally.

fn main() {
    let k = lm_secrets::probe_keyring();
    println!("{}", k.as_str());
    eprintln!("backend={} detail={:?}", k.backend().as_str(), k);
}
