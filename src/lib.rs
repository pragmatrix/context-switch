mod audio_tracer;
mod context_switch;
mod protocol;

#[cfg(test)]
mod tests;

pub use audio_tracer::AudioTracer;
pub use context_switch::*;
pub use context_switch_core::*;
pub use protocol::*;
pub use speech_gate::make_speech_gate_processor;

/// Installs aws-lc-rs as the process-wide rustls crypto provider, so every TLS connection
/// prefers post-quantum key exchange (X25519MLKEM768).
///
/// A program calls this at startup, before any service connects. The services' TLS clients,
/// including third-party ones that offer no way to pass a provider, use the process default.
/// Without it, rustls cannot pick a default on its own, because both the ring and the
/// aws-lc-rs providers are compiled in.
///
/// # Panics
///
/// Panics if another provider was installed first, because connections would then use it.
pub fn install_tls_crypto_provider() {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("aws-lc-rs must be the first rustls crypto provider installed");
}

pub mod services {
    pub use aristech::AristechSynthesize;
    pub use aristech::AristechTranscribe;
    pub use azure::AzureSynthesize;
    pub use azure::AzureTranscribe;
    pub use deepgram_service::DeepgramTranscribe;
    pub use elevenlabs::ElevenLabsSynthesize;
    pub use elevenlabs::ElevenLabsTranscribe;
    pub use google_dialog::GoogleDialog;
    pub use google_transcribe::GoogleTranscribe;
    pub use microsoft_voice_live::MicrosoftVoiceLiveTranscribe;
}
