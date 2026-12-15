//! Additional helpers for multisig signing.

use anyhow::{Context, Error};
use serde::{Deserialize, Serialize};
use sui_sdk_types::{Address, MultisigCommittee, SignedTransaction, Transaction, UserSignature};

use crate::Keystore;

/// Data needed for signing as a multisig.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MultisigIntent {
    pub committee: MultisigCommittee,
    /// The indexes of the public keys in `committee` to sign for.
    pub signers: Vec<usize>,
}

/// Sign the transaction data with the private key(s) for an address.
///
/// If the address is a native Sui multisig, `multisig_intent` should be specified to tell the
/// function which constituents to sign for.
pub fn sign_for_address(
    transaction: &Transaction,
    address: Address,
    multisig_intent: Option<MultisigIntent>,
    keystore: &Keystore,
) -> Result<UserSignature, Error> {
    let signature = if let Some(intent) = multisig_intent {
        let msig_address = intent.committee.derive_address();
        anyhow::ensure!(
            msig_address == address,
            "multisig address {msig_address} doesn't match target address {address}"
        );
        UserSignature::Multisig(keystore.multisign_tx(
            transaction,
            intent.committee,
            &intent.signers,
        )?)
    } else {
        UserSignature::Simple(keystore.sign_tx(transaction, address)?)
    };
    Ok(signature)
}

/// Signs a transaction for all required signers and assembles a [`SignedTransaction`].
///
/// This is a convenience wrapper around [`signatures`] that bundles the transaction data with
/// the collected signatures into a ready-to-submit [`SignedTransaction`].
pub fn signed_transaction(
    transaction: Transaction,
    multisig_sender: Option<MultisigIntent>,
    multisig_sponsor: Option<MultisigIntent>,
    keystore: &Keystore,
) -> Result<SignedTransaction, Error> {
    let sigs = signatures(&transaction, multisig_sender, multisig_sponsor, keystore)?;
    Ok(SignedTransaction {
        transaction,
        signatures: sigs,
    })
}

/// The addresses whose keys sign for a transaction's sender and gas owner.
///
/// Sui lets an address list other addresses that may sign for it (`sui::address_alias`). A
/// transaction naming address `X` as sender or gas owner is valid when one of `X`'s address
/// aliases signs it. Each field names the alias that signs for that role. `None` means the
/// role's own address signs.
///
/// This is unrelated to the keystore's [`Alias`](crate::Alias), which is a local nickname for a
/// key.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AliasSigners {
    /// Signs for [`Transaction::sender`].
    pub sender: Option<Address>,
    /// Signs for the gas owner. Ignored when the sender owns the gas inputs.
    pub sponsor: Option<Address>,
}

/// Computes the required signatures for a transaction's data.
///
/// [`Transaction`] has a sender and a sponsor (which may be equal to sender), which are
/// [`Address`]es. This function then gets that information and knows who it has to sign for.
///
/// For simple cases, it just uses those `Address`es and signs for them using the [`Keystore`].
///
/// However, there's no way to know if `Address` corresponds to a multisig. So the function has
/// two optional arguments: `multisig_sender` and `multisig_sponsor`. They exist so that the caller
/// can tell the function if the sender and/or sponsor are multisigs. Their value encodes all the
/// public keys that compose the multisig, their weights, and the threshold (public information).
///
/// The function can then sign for the simple addresses that compose the multisig (assuming
/// [`Keystore`] has the private keys for each) and combine the simple signatures into a generic
/// signature.
///
/// The [`MultisigIntent`] message declares what public keys the [`Keystore`] has to sign for. It's
/// not required to sign for all of them, only a subset that has enough weight.
pub fn signatures(
    transaction: &Transaction,
    multisig_sender: Option<MultisigIntent>,
    multisig_sponsor: Option<MultisigIntent>,
    keystore: &Keystore,
) -> Result<Vec<UserSignature>, Error> {
    signatures_with_aliases(
        transaction,
        multisig_sender,
        multisig_sponsor,
        AliasSigners::default(),
        keystore,
    )
}

/// Like [`signatures`], but signs with the address aliases in `aliases` where one is set.
///
/// An alias replaces the address this function signs with. It never changes the transaction. The
/// function does not check that the alias belongs to the sender's or gas owner's alias set: Sui
/// rejects the transaction if it does not.
///
/// A multisig intent for an aliased role describes the alias, so its committee must derive the
/// alias address.
///
/// It returns one signature when the sender owns the gas inputs and two otherwise, even when the
/// same key signs for both roles. Sui requires one signature per required signer.
pub fn signatures_with_aliases(
    transaction: &Transaction,
    multisig_sender: Option<MultisigIntent>,
    multisig_sponsor: Option<MultisigIntent>,
    aliases: AliasSigners,
    keystore: &Keystore,
) -> Result<Vec<UserSignature>, Error> {
    let sender = transaction.sender;
    let sender_signer = aliases.sender.unwrap_or(sender);
    let sender_signature = sign_for_address(transaction, sender_signer, multisig_sender, keystore)
        .with_context(|| signing_context("sender", sender, sender_signer))?;
    let mut signatures = vec![sender_signature];

    let sponsor = transaction.gas_payment.owner;
    if sender == sponsor {
        if multisig_sponsor.is_some() {
            log::warn!("Ignoring multisig_sponsor since sender owns the gas inputs");
        };
        if aliases.sponsor.is_some() {
            log::warn!("Ignoring the sponsor's address alias since sender owns the gas inputs");
        };
    } else {
        let sponsor_signer = aliases.sponsor.unwrap_or(sponsor);
        signatures.push(
            sign_for_address(transaction, sponsor_signer, multisig_sponsor, keystore)
                .with_context(|| signing_context("sponsor", sponsor, sponsor_signer))?,
        );
    };
    Ok(signatures)
}

fn signing_context(role: &str, owner: Address, signer: Address) -> String {
    if owner == signer {
        format!("Signing for {role}")
    } else {
        format!("Signing for {role} {owner} with its address alias {signer}")
    }
}

#[cfg(test)]
mod tests {
    use base64ct::{Base64, Encoding as _};
    use sui_crypto::Verifier as _;
    use sui_crypto::multisig::MultisigVerifier;
    use sui_crypto::simple::SimpleVerifier;
    use sui_sdk_types::{
        GasPayment, MultisigMember, ProgrammableTransaction, TransactionExpiration, TransactionKind,
    };

    use super::*;
    use crate::PublicKey;
    use crate::keystore::keypair_from_base64;

    // Seed `[2; 32]`, the key behind Sui's golden ML-DSA-65 address.
    const MLDSA65_KEY: &str = "BwICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgIC";

    /// An Ed25519 keystore entry: the flag byte, then a 32-byte seed.
    fn ed25519_key(seed: u8) -> String {
        Base64::encode_string(&[&[0][..], &[seed; 32]].concat())
    }

    fn address_of(entry: &str) -> Address {
        PublicKey::from(keypair_from_base64(entry).expect("keypair").public_key())
            .address()
            .expect("address")
    }

    fn keystore(entries: &[&str]) -> (Keystore, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sui.keystore");
        std::fs::write(&path, serde_json::to_vec(entries).expect("json")).expect("write");
        (Keystore::new(path).expect("keystore"), dir)
    }

    fn transaction(sender: Address, sponsor: Address) -> Transaction {
        Transaction {
            kind: TransactionKind::ProgrammableTransaction(ProgrammableTransaction {
                inputs: vec![],
                commands: vec![],
            }),
            sender,
            gas_payment: GasPayment {
                objects: vec![],
                owner: sponsor,
                price: 1_000,
                budget: 1_000_000,
            },
            expiration: TransactionExpiration::None,
        }
    }

    /// The address that a simple `signature` over `transaction` proves, after verifying it.
    fn verified_signer(transaction: &Transaction, signature: &UserSignature) -> Address {
        let UserSignature::Simple(simple) = signature else {
            panic!("expected a simple signature, got {signature:?}");
        };
        SimpleVerifier
            .verify(&transaction.signing_digest(), simple)
            .expect("signature verifies");
        simple.derive_address()
    }

    #[test]
    fn no_aliases_matches_signatures() {
        let (owner_key, sponsor_key) = (ed25519_key(1), ed25519_key(2));
        let (keystore, _dir) = keystore(&[&owner_key, &sponsor_key]);
        let tx = transaction(address_of(&owner_key), address_of(&sponsor_key));

        let plain = signatures(&tx, None, None, &keystore).expect("sign");
        let with_default =
            signatures_with_aliases(&tx, None, None, AliasSigners::default(), &keystore)
                .expect("sign");

        // Ed25519 signatures are deterministic, so the two calls agree byte for byte.
        assert_eq!(plain, with_default);
        assert_eq!(plain.len(), 2);
    }

    #[test]
    fn a_sender_alias_signs_for_a_sender_whose_key_is_absent() {
        let owner = address_of(&ed25519_key(1));
        let (keystore, _dir) = keystore(&[MLDSA65_KEY]);
        let alias = address_of(MLDSA65_KEY);
        let tx = transaction(owner, owner);
        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: None,
        };

        let signed = signatures_with_aliases(&tx, None, None, aliases, &keystore).expect("sign");

        assert_eq!(signed.len(), 1);
        assert_eq!(verified_signer(&tx, &signed[0]), alias);
        assert_eq!(tx.sender, owner, "the transaction keeps its sender");
    }

    #[test]
    fn a_sponsor_alias_signs_for_the_gas_owner_only() {
        let (sender_key, alias_key) = (ed25519_key(1), ed25519_key(3));
        let (keystore, _dir) = keystore(&[&sender_key, &alias_key]);
        let (sender, sponsor) = (address_of(&sender_key), address_of(&ed25519_key(2)));
        let alias = address_of(&alias_key);
        let tx = transaction(sender, sponsor);
        let aliases = AliasSigners {
            sender: None,
            sponsor: Some(alias),
        };

        let signed = signatures_with_aliases(&tx, None, None, aliases, &keystore).expect("sign");

        assert_eq!(signed.len(), 2);
        assert_eq!(verified_signer(&tx, &signed[0]), sender);
        assert_eq!(verified_signer(&tx, &signed[1]), alias);
    }

    #[test]
    fn one_key_aliased_to_both_roles_signs_twice() {
        let (keystore, _dir) = keystore(&[MLDSA65_KEY]);
        let alias = address_of(MLDSA65_KEY);
        let tx = transaction(address_of(&ed25519_key(1)), address_of(&ed25519_key(2)));
        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: Some(alias),
        };

        let signed = signatures_with_aliases(&tx, None, None, aliases, &keystore).expect("sign");

        assert_eq!(signed.len(), 2, "Sui wants one signature per signer");
        assert_eq!(verified_signer(&tx, &signed[0]), alias);
        assert_eq!(verified_signer(&tx, &signed[1]), alias);
    }

    #[test]
    fn a_sponsor_alias_is_ignored_when_the_sender_pays_gas() {
        let sender_key = ed25519_key(1);
        let (keystore, _dir) = keystore(&[&sender_key]);
        let sender = address_of(&sender_key);
        let tx = transaction(sender, sender);
        // No key for this alias: signing with it would fail.
        let aliases = AliasSigners {
            sender: None,
            sponsor: Some(address_of(&ed25519_key(9))),
        };

        let signed = signatures_with_aliases(&tx, None, None, aliases, &keystore).expect("sign");

        assert_eq!(signed.len(), 1);
        assert_eq!(verified_signer(&tx, &signed[0]), sender);
    }

    #[test]
    fn an_alias_equal_to_the_owner_signs_with_the_owners_key() {
        let sender_key = ed25519_key(1);
        let (keystore, _dir) = keystore(&[&sender_key]);
        let sender = address_of(&sender_key);
        let tx = transaction(sender, sender);
        let aliases = AliasSigners {
            sender: Some(sender),
            sponsor: None,
        };

        let aliased = signatures_with_aliases(&tx, None, None, aliases, &keystore).expect("sign");

        assert_eq!(
            aliased,
            signatures(&tx, None, None, &keystore).expect("sign")
        );
    }

    #[test]
    fn a_missing_alias_key_names_the_owner_and_the_alias() {
        let sender_key = ed25519_key(1);
        // The sender's own key is here. The alias must not fall back to it.
        let (keystore, _dir) = keystore(&[&sender_key]);
        let sender = address_of(&sender_key);
        let alias = address_of(&ed25519_key(9));
        let tx = transaction(sender, sender);
        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: None,
        };

        let error = signatures_with_aliases(&tx, None, None, aliases, &keystore)
            .expect_err("no key for the alias");

        let error = format!("{error:#}");
        assert!(
            error.contains(&format!(
                "Signing for sender {sender} with its address alias {alias}"
            )),
            "{error}"
        );
        assert!(error.contains("unable to find keypair"), "{error}");
    }

    #[test]
    fn a_multisig_intent_for_an_aliased_role_describes_the_alias() {
        let (member_a, member_b) = (ed25519_key(4), ed25519_key(5));
        let (keystore, _dir) = keystore(&[&member_a, &member_b]);
        let members = [&member_a, &member_b]
            .map(|entry| MultisigMember::new(keypair_from_base64(entry).unwrap().public_key(), 1))
            .to_vec();
        let committee = MultisigCommittee::new(members, 2);
        let alias = committee.derive_address();
        let owner = address_of(&ed25519_key(1));
        let tx = transaction(owner, owner);
        let intent = MultisigIntent {
            committee,
            signers: vec![0, 1],
        };

        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: None,
        };
        let signed = signatures_with_aliases(&tx, Some(intent.clone()), None, aliases, &keystore)
            .expect("sign");
        let [UserSignature::Multisig(multisig)] = signed.as_slice() else {
            panic!("expected one multisig signature, got {signed:?}");
        };
        MultisigVerifier::new()
            .verify(&tx.signing_digest(), multisig)
            .expect("multisig verifies");

        // Without the alias, the intent describes neither the sender nor its signer.
        let error = signatures(&tx, Some(intent), None, &keystore).expect_err("wrong address");
        assert!(format!("{error:#}").contains("doesn't match"), "{error:#}");
    }
}
