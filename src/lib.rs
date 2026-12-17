mod audio_tracer;
mod context_switch;
mod protocol;
mod tls;

#[cfg(test)]
mod tests;

pub use audio_tracer::AudioTracer;
pub use context_switch::*;
pub use context_switch_core::*;
pub use protocol::*;
pub use speech_gate::make_speech_gate_processor;
pub use tls::install_tls_crypto_provider;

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
