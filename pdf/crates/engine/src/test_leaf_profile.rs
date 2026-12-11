use der::asn1::OctetString;
use rsa::sha2::Digest;
use sha1::Sha1;
use spki::SubjectPublicKeyInfoRef;
use x509_cert::builder::{Result, profile::BuilderProfile};
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, KeyUsage, KeyUsages, SubjectKeyIdentifier,
};
use x509_cert::ext::{Extension, ToExtension};
use x509_cert::name::Name;
use x509_cert::TbsCertificate;

pub struct LeafProfile {
    pub subject: Name,
    pub issuer: Option<Name>,
    pub key_encipherment: bool,
}

impl BuilderProfile for LeafProfile {
    fn get_issuer(&self, subject: &Name) -> Name {
        self.issuer.as_ref().unwrap_or(subject).clone()
    }

    fn get_subject(&self) -> Name {
        self.subject.clone()
    }

    fn build_extensions(
        &self,
        subject_key: SubjectPublicKeyInfoRef<'_>,
        issuer_key: SubjectPublicKeyInfoRef<'_>,
        tbs: &TbsCertificate,
    ) -> Result<Vec<Extension>> {
        let subject_id = OctetString::new(Sha1::digest(subject_key.subject_public_key.raw_bytes()).to_vec())?;
        let issuer_id = OctetString::new(Sha1::digest(issuer_key.subject_public_key.raw_bytes()).to_vec())?;
        let mut extensions = Vec::new();
        extensions.push((&SubjectKeyIdentifier(subject_id)).to_extension(tbs.subject(), &extensions)?);
        extensions.push((&AuthorityKeyIdentifier {
            key_identifier: Some(issuer_id),
            authority_cert_issuer: None,
            authority_cert_serial_number: None,
        }).to_extension(tbs.subject(), &extensions)?);
        extensions.push((&BasicConstraints {
            ca: false,
            path_len_constraint: None,
        }).to_extension(tbs.subject(), &extensions)?);
        let mut usage = KeyUsages::DigitalSignature | KeyUsages::NonRepudiation;
        if self.key_encipherment {
            usage |= KeyUsages::KeyEncipherment;
        }
        extensions.push((&KeyUsage(usage)).to_extension(tbs.subject(), &extensions)?);
        Ok(extensions)
    }
}
