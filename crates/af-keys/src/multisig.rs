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

/// Address aliases that sign in place of a transaction's sender and gas owner.
///
/// An address can list other addresses in its `sui::address_alias` set, and Sui accepts a
/// signature from any of them on a transaction that names the address as sender or gas owner.
/// `None` means the role's own address signs.
///
/// Do not confuse it with the keystore's [`Alias`](crate::Alias), a local nickname for a key.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct AliasSigners {
    /// Signs for [`Transaction::sender`].
    pub sender: Option<Address>,
    /// Signs for the gas owner. [`signatures_with_aliases`] ignores it when the sender owns the
    /// gas inputs.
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

/// Like [`signatures`], but each role with an alias in `aliases` signs with the alias's key.
///
/// The function trusts `aliases`. Sui rejects the transaction when the sender's or gas owner's
/// alias set lacks the alias that signed.
///
/// A multisig intent for an aliased role must describe the alias: the committee's address has to
/// equal the alias.
///
/// Returns one signature when the sender owns the gas inputs and two otherwise, even when one
/// key signs for both roles, because Sui counts one signature per required signer.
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
    use sui_crypto::Verifier as _;
    use sui_crypto::multisig::MultisigVerifier;
    use sui_crypto::simple::SimpleVerifier;
    use sui_sdk_types::MultisigMember;

    use super::*;
    use crate::keystore::keypair_from_base64;
    use crate::keystore::tests::{
        MLDSA65_ADDRESS, MLDSA65_PRIVATE_KEY, TESTING_ADDRESSES, TESTING_PRIVATE_KEYS, dummy_tx,
        write_keystore,
    };

    fn address(index: usize) -> Result<Address, Error> {
        Ok(Address::from_hex(TESTING_ADDRESSES[index])?)
    }

    fn sponsored_tx(sender: Address, sponsor: Address) -> Transaction {
        let mut transaction = dummy_tx(sender);
        transaction.gas_payment.owner = sponsor;
        transaction
    }

    /// Verifies `signature` over `transaction` and returns the address of the key that made it.
    fn verified_signer(
        transaction: &Transaction,
        signature: &UserSignature,
    ) -> Result<Address, Error> {
        let UserSignature::Simple(simple) = signature else {
            anyhow::bail!("expected a simple signature, got {signature:?}");
        };
        SimpleVerifier.verify(&transaction.signing_digest(), simple)?;
        Ok(simple.derive_address())
    }

    #[test]
    fn signatures_signs_for_the_sender_then_the_gas_owner() -> Result<(), Error> {
        let (_dir, path) = write_keystore(&TESTING_PRIVATE_KEYS[..2])?;
        let keystore = Keystore::new(path)?;
        let (sender, sponsor) = (address(0)?, address(1)?);
        let transaction = sponsored_tx(sender, sponsor);

        let signed = signatures(&transaction, None, None, &keystore)?;

        // Ed25519 is deterministic, so each signature equals the keystore's own for that address.
        assert_eq!(
            signed,
            [
                UserSignature::Simple(keystore.sign_tx(&transaction, sender)?),
                UserSignature::Simple(keystore.sign_tx(&transaction, sponsor)?),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_sender_alias_signs_for_a_sender_whose_key_is_absent() -> Result<(), Error> {
        let (_dir, path) = write_keystore(&[MLDSA65_PRIVATE_KEY])?;
        let keystore = Keystore::new(path)?;
        let alias = Address::from_hex(MLDSA65_ADDRESS)?;
        let transaction = dummy_tx(address(0)?);
        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: None,
        };

        let signed = signatures_with_aliases(&transaction, None, None, aliases, &keystore)?;

        assert_eq!(signed.len(), 1);
        assert_eq!(verified_signer(&transaction, &signed[0])?, alias);
        Ok(())
    }

    #[test]
    fn a_sponsor_alias_signs_for_the_gas_owner() -> Result<(), Error> {
        let (_dir, path) = write_keystore(&[TESTING_PRIVATE_KEYS[0], TESTING_PRIVATE_KEYS[2]])?;
        let keystore = Keystore::new(path)?;
        let (sender, alias) = (address(0)?, address(2)?);
        let transaction = sponsored_tx(sender, address(1)?);
        let aliases = AliasSigners {
            sender: None,
            sponsor: Some(alias),
        };

        let signed = signatures_with_aliases(&transaction, None, None, aliases, &keystore)?;

        assert_eq!(signed.len(), 2);
        assert_eq!(verified_signer(&transaction, &signed[0])?, sender);
        assert_eq!(verified_signer(&transaction, &signed[1])?, alias);
        Ok(())
    }

    #[test]
    fn one_key_aliased_to_both_roles_signs_twice() -> Result<(), Error> {
        let (_dir, path) = write_keystore(&[MLDSA65_PRIVATE_KEY])?;
        let keystore = Keystore::new(path)?;
        let alias = Address::from_hex(MLDSA65_ADDRESS)?;
        let transaction = sponsored_tx(address(0)?, address(1)?);
        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: Some(alias),
        };

        let signed = signatures_with_aliases(&transaction, None, None, aliases, &keystore)?;

        assert_eq!(signed.len(), 2, "Sui wants one signature per signer");
        assert_eq!(verified_signer(&transaction, &signed[0])?, alias);
        assert_eq!(verified_signer(&transaction, &signed[1])?, alias);
        Ok(())
    }

    #[test]
    fn a_sponsor_alias_is_ignored_when_the_sender_pays_gas() -> Result<(), Error> {
        let (_dir, path) = write_keystore(&[TESTING_PRIVATE_KEYS[0]])?;
        let keystore = Keystore::new(path)?;
        let sender = address(0)?;
        let transaction = dummy_tx(sender);
        // No key for this alias: signing with it would fail.
        let aliases = AliasSigners {
            sender: None,
            sponsor: Some(address(3)?),
        };

        let signed = signatures_with_aliases(&transaction, None, None, aliases, &keystore)?;

        assert_eq!(signed.len(), 1);
        assert_eq!(verified_signer(&transaction, &signed[0])?, sender);
        Ok(())
    }

    #[test]
    fn a_missing_alias_key_names_the_owner_and_the_alias() -> Result<(), Error> {
        // The keystore holds both owners' keys, so a fallback to them would make these calls
        // succeed.
        let (_dir, path) = write_keystore(&TESTING_PRIVATE_KEYS[..2])?;
        let keystore = Keystore::new(path)?;
        let (sender, sponsor, alias) = (address(0)?, address(1)?, address(3)?);
        let transaction = sponsored_tx(sender, sponsor);

        let aliases = AliasSigners {
            sender: Some(alias),
            sponsor: None,
        };
        let error = signatures_with_aliases(&transaction, None, None, aliases, &keystore)
            .expect_err("no key for the sender's alias");
        let error = format!("{error:#}");
        assert!(
            error.contains(&format!(
                "Signing for sender {sender} with its address alias {alias}"
            )),
            "{error}"
        );
        assert!(error.contains("unable to find keypair"), "{error}");

        let aliases = AliasSigners {
            sender: None,
            sponsor: Some(alias),
        };
        let error = signatures_with_aliases(&transaction, None, None, aliases, &keystore)
            .expect_err("no key for the sponsor's alias");
        assert!(
            format!("{error:#}").contains(&format!(
                "Signing for sponsor {sponsor} with its address alias {alias}"
            )),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn a_multisig_intent_for_an_aliased_role_describes_the_alias() -> Result<(), Error> {
        let entries = &TESTING_PRIVATE_KEYS[..2];
        let (_dir, path) = write_keystore(entries)?;
        let keystore = Keystore::new(path)?;
        let members = entries
            .iter()
            .map(|entry| {
                Ok(MultisigMember::new(
                    keypair_from_base64(entry)?.public_key(),
                    1,
                ))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let committee = MultisigCommittee::new(members, 2);
        let aliases = AliasSigners {
            sender: Some(committee.derive_address()),
            sponsor: None,
        };
        let transaction = dummy_tx(address(3)?);
        let intent = MultisigIntent {
            committee,
            signers: vec![0, 1],
        };

        let signed = signatures_with_aliases(&transaction, Some(intent), None, aliases, &keystore)?;

        let [UserSignature::Multisig(multisig)] = signed.as_slice() else {
            anyhow::bail!("expected one multisig signature, got {signed:?}");
        };
        MultisigVerifier::new().verify(&transaction.signing_digest(), multisig)?;
        Ok(())
    }
}
