use anyhow::{Error, bail};
use sui_sdk_types::{Address, UserSignature};

/// Checks if the signer of the signature matches the provided address.
///
/// Checks both padded and unpadded addresses for zkLogin v1 signatures.
/// Fails for Multisig signature as it has combined address only.
pub fn is_signature_signer(signature: &UserSignature, signer: Address) -> Result<bool, Error> {
    if let UserSignature::Multisig(_) = signature {
        bail!("failed to verify multisig signature signer as it has only combined address")
    }
    Ok(signature
        .derive_addresses()
        .any(|address| address == signer))
}
