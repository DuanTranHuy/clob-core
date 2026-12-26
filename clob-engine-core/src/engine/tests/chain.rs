use super::*;
use scale_codec::{Decode, Encode};

#[test]
fn state_hash_tracks_state_and_survives_a_codec_roundtrip() {
	let mut a = Harness::listed();
	let mut b = Harness::listed();
	assert_eq!(a.engine.state_hash(), b.engine.state_hash());
	a.deposit(acct(1), QUOTE, 5);
	assert_ne!(a.engine.state_hash(), b.engine.state_hash());
	b.deposit(acct(1), QUOTE, 5);
	assert_eq!(a.engine.state_hash(), b.engine.state_hash());
	let decoded = Engine::decode(&mut &a.engine.encode()[..]).unwrap();
	assert_eq!(decoded, a.engine);
	assert_eq!(decoded.state_hash(), a.engine.state_hash());
}
