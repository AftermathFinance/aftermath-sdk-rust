use serde::{Deserialize, Serialize};
use sui_sdk_types::bcs::{FromBcs, ToBcs};
use sui_sdk_types::{Address, MultisigMemberPublicKey, SimpleSignature, UserSignature};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PublicKey(MultisigMemberPublicKey);

impl From<MultisigMemberPublicKey> for PublicKey {
    fn from(pk: MultisigMemberPublicKey) -> Self {
        Self(pk)
    }
}

impl TryFrom<&UserSignature> for PublicKey {
    type Error = anyhow::Error;
    fn try_from(signature: &UserSignature) -> Result<Self, anyhow::Error> {
        Ok(match signature {
            UserSignature::Simple(SimpleSignature::Ed25519 { public_key, .. }) => {
                Self(MultisigMemberPublicKey::Ed25519(*public_key))
            }
            UserSignature::Simple(SimpleSignature::Secp256k1 { public_key, .. }) => {
                Self(MultisigMemberPublicKey::Secp256k1(*public_key))
            }
            UserSignature::Simple(SimpleSignature::Secp256r1 { public_key, .. }) => {
                Self(MultisigMemberPublicKey::Secp256r1(*public_key))
            }
            UserSignature::Simple(SimpleSignature::MlDsa65 { public_key, .. }) => {
                Self(MultisigMemberPublicKey::MlDsa65(public_key.clone()))
            }
            UserSignature::ZkLogin(zk_login_authenticator) => {
                Self(MultisigMemberPublicKey::ZkLogin(
                    zk_login_authenticator.inputs.public_identifier().clone(),
                ))
            }
            UserSignature::ZkLoginV2(zk_login_authenticator) => Self(
                MultisigMemberPublicKey::ZkLoginV2(zk_login_authenticator.public_identifier()),
            ),
            UserSignature::Passkey(passkey_authenticator) => Self(
                MultisigMemberPublicKey::Passkey(passkey_authenticator.public_key()),
            ),
            s => anyhow::bail!(
                "unable to extract public key from signature with scheme {}",
                s.scheme().name(),
            ),
        })
    }
}

impl PublicKey {
    pub fn from_base64(base64: &str) -> Result<Self, anyhow::Error> {
        let pk = MultisigMemberPublicKey::from_bcs_base64(base64)?;
        Ok(Self(pk))
    }
    pub fn to_base64(&self) -> String {
        self.0
            .to_bcs_base64()
            .expect("serializing PublicKey to BCS should not fail")
    }
    pub fn address(&self) -> Result<Address, anyhow::Error> {
        Ok(match &self.0 {
            MultisigMemberPublicKey::Ed25519(public_key) => public_key.derive_address(),
            MultisigMemberPublicKey::Secp256k1(public_key) => public_key.derive_address(),
            MultisigMemberPublicKey::Secp256r1(public_key) => public_key.derive_address(),
            MultisigMemberPublicKey::Passkey(public_key) => public_key.derive_address(),
            MultisigMemberPublicKey::MlDsa65(public_key) => public_key.derive_address(),
            _ => anyhow::bail!("unable to extract single address from public key {self:?}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::is_signature_signer;

    // Copied from sui-sdk-types 0.5.0 (`src/crypto/fixtures`); its own tests pin the same addresses.
    const MLDSA65_SIGNATURE: &str = include_str!("fixtures/mldsa65-personal-message-signature");
    const ZKLOGIN_V2_SIGNATURE: &str = include_str!("fixtures/zklogin-v2-signature");

    #[test]
    fn mldsa65_signature() -> anyhow::Result<()> {
        let signature = UserSignature::from_base64(MLDSA65_SIGNATURE.trim())?;
        let address = Address::from_hex(
            "0xa44576e02f83a9e1bddac6fd742a77931d1689d9a61122eb3125dee425f6dd36",
        )?;

        let public_key = PublicKey::try_from(&signature)?;
        assert_eq!(public_key.address()?, address);
        assert_eq!(PublicKey::from_base64(&public_key.to_base64())?, public_key);
        assert!(is_signature_signer(&signature, address)?);
        assert!(!is_signature_signer(&signature, Address::ZERO)?);
        Ok(())
    }

    #[test]
    fn zklogin_v2_signature() -> anyhow::Result<()> {
        let signature = UserSignature::from_base64(ZKLOGIN_V2_SIGNATURE.trim())?;
        let address = Address::from_hex(
            "0xe707c321903df628ef59dd6e94ddf1cd06bad7900fe3ea3fcdde683ba207734d",
        )?;

        let public_key = PublicKey::try_from(&signature)?;
        assert_eq!(PublicKey::from_base64(&public_key.to_base64())?, public_key);
        assert!(is_signature_signer(&signature, address)?);
        assert!(!is_signature_signer(&signature, Address::ZERO)?);
        Ok(())
    }
}
