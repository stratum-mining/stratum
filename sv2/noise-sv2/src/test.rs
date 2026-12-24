use crate::{handshake::HandshakeOp, initiator::Initiator, responder::Responder};

#[test]
#[cfg(feature = "std")]
#[cfg_attr(miri, ignore)]
fn test_1() {
    let key_pair = Responder::generate_key();

    let mut initiator = Initiator::new(key_pair.public_key().into());
    let responder = Responder::new(key_pair, 31449600);
    let first_message = initiator.step_0().unwrap();
    let (second_message, mut responder_engine) = responder.step_1(first_message).unwrap();
    let (mut initiator_engine, certificate) = initiator.step_2(second_message).unwrap();
    assert_eq!(certificate.authority_pubkey, key_pair.x_only_public_key().0);
    // The server static pubkey is the one the authority signed.
    assert_eq!(
        certificate.signature_noise_message.verify_with_now(
            &certificate.server_static_pubkey,
            &certificate.authority_pubkey,
            certificate.signature_noise_message.valid_from,
        ),
        Ok(())
    );
    let mut message = "ciao".as_bytes().to_vec();
    initiator_engine.encrypt(&mut message).unwrap();
    assert!(message != "ciao".as_bytes().to_vec());
    responder_engine.decrypt(&mut message).unwrap();

    assert!(message == "ciao".as_bytes().to_vec());
}

#[test]
#[cfg_attr(miri, ignore)]
fn test_1_with_rng() {
    let key_pair = Responder::generate_key_with_rng(&mut rand::thread_rng());

    let mut initiator: Box<Initiator> =
        Initiator::new_with_rng(key_pair.public_key().into(), &mut rand::thread_rng());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;
    let responder = Responder::new_with_now_rng(key_pair, 31449600, now, &mut rand::thread_rng());
    let first_message = initiator.step_0().unwrap();
    let (second_message, mut responder_engine) = responder.step_1(first_message).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;
    let (mut initiator_engine, _certificate) =
        initiator.step_2_with_now(second_message, now).unwrap();
    let mut message = "ciao".as_bytes().to_vec();
    initiator_engine.encrypt(&mut message).unwrap();
    assert!(message != "ciao".as_bytes().to_vec());
    responder_engine.decrypt(&mut message).unwrap();

    assert!(message == "ciao".as_bytes().to_vec());
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(miri, ignore)]
fn initiator_rejects_a_certificate_from_another_authority() {
    use crate::Error;

    let authority = Responder::generate_key();
    let other_authority = Responder::generate_key();
    let mut initiator = Initiator::new(other_authority.public_key().into());
    let responder = Responder::new(authority, 60);
    let first_message = initiator.step_0().unwrap();
    let (second_message, _) = responder.step_1(first_message).unwrap();
    assert!(matches!(
        initiator.step_2(second_message),
        Err(Error::InvalidCertificate {
            reason: crate::CertificateError::InvalidSignature,
            ..
        })
    ));
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(miri, ignore)]
fn pre_issued_certificate_is_sent_verbatim() {
    use crate::{signature_message::SignatureNoiseMessage, Error};

    // Issued where the authority private key lives; the responder never sees that key.
    let authority = Responder::generate_key();
    let server_static = Responder::generate_key();
    let issue = |valid_from: u32, not_valid_after: u32| {
        SignatureNoiseMessage::sign(
            valid_from,
            not_valid_after,
            &server_static.x_only_public_key().0,
            &authority,
        )
    };
    let handshake = |certificate| {
        let mut initiator = Initiator::new(authority.public_key().into());
        let responder = Responder::from_certificate(server_static, certificate);
        let first_message = initiator.step_0().unwrap();
        let (second_message, responder_engine) = responder.step_1(first_message).unwrap();
        initiator
            .step_2(second_message)
            .map(|(initiator_engine, _certificate)| (initiator_engine, responder_engine))
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as u32;

    let (mut initiator_engine, mut responder_engine) =
        handshake(issue(now - 60, now + 60)).unwrap();
    let mut message = "ciao".as_bytes().to_vec();
    initiator_engine.encrypt(&mut message).unwrap();
    assert!(message != "ciao".as_bytes().to_vec());
    responder_engine.decrypt(&mut message).unwrap();
    assert!(message == "ciao".as_bytes().to_vec());

    // The validity window travels inside the certificate: an expired one is sent as is, and the
    // initiator rejects it.
    assert!(matches!(
        handshake(issue(now - 120, now - 60)),
        Err(Error::InvalidCertificate {
            reason: crate::CertificateError::Expired { .. },
            ..
        })
    ));

    // So is one that the authority issued for another static key, which is what pairing the
    // wrong key file with a certificate amounts to.
    let other_static = Responder::generate_key();
    let for_another_key = SignatureNoiseMessage::sign(
        now - 60,
        now + 60,
        &other_static.x_only_public_key().0,
        &authority,
    );
    assert!(matches!(
        handshake(for_another_key),
        Err(Error::InvalidCertificate {
            reason: crate::CertificateError::InvalidSignature,
            ..
        })
    ));
}

#[test]
#[cfg_attr(miri, ignore)]
fn ephemeral_keys_on_the_wire_are_not_the_fixed_encoding_of_their_point() {
    use secp256k1::{ellswift::ElligatorSwift, PublicKey};

    // What an observer can compute from the wire bytes alone.
    fn fixed_encoding(wire: &[u8]) -> [u8; 64] {
        let point = PublicKey::from_ellswift(ElligatorSwift::from_array(wire.try_into().unwrap()));
        ElligatorSwift::from_pubkey(point).to_array()
    }

    let key_pair = Responder::generate_key_with_rng(&mut rand::thread_rng());
    let mut initiator =
        Initiator::new_with_rng(key_pair.public_key().into(), &mut rand::thread_rng());
    let responder = Responder::new_with_now_rng(key_pair, 60, 100, &mut rand::thread_rng());

    let first_message = initiator.step_0().unwrap();
    let (second_message, _) = responder.step_1(first_message).unwrap();

    assert_ne!(first_message, fixed_encoding(&first_message));
    assert_ne!(second_message[..64], fixed_encoding(&second_message[..64]));
    // The initiator derives the session from the encoding it sent.
    initiator.step_2_with_now(second_message, 100).unwrap();
}

#[test]
#[cfg_attr(miri, ignore)]
fn ephemeral_keys_on_the_wire_have_either_parity() {
    let key_pair = Responder::generate_key_with_rng(&mut rand::thread_rng());
    // The last bit of an ElligatorSwift encoding is the parity of the Y coordinate of the point
    // it encodes. Indexed by role, then by the value of that bit.
    let mut seen = [[false; 2]; 2];

    for _ in 0..64 {
        let mut initiator =
            Initiator::new_with_rng(key_pair.public_key().into(), &mut rand::thread_rng());
        let responder = Responder::new_with_now_rng(key_pair, 60, 100, &mut rand::thread_rng());
        let first_message = initiator.step_0().unwrap();
        let (second_message, _) = responder.step_1(first_message).unwrap();
        seen[0][usize::from(first_message[63] & 1)] = true;
        seen[1][usize::from(second_message[63] & 1)] = true;
        // The session is derived whichever parity the two keys have.
        initiator.step_2_with_now(second_message, 100).unwrap();
    }

    assert_eq!(seen, [[true; 2]; 2]);
}
