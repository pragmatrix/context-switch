//! A context switch demo. Runs locally, gets voice data from your current microphone.

use std::collections::VecDeque;
use std::env;
use std::num::{NonZeroU16, NonZeroU32};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use azure::AzureTranslate;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rodio::{DeviceSinkBuilder, Player, Source};
use tokio::select;
use tokio::sync::mpsc::{UnboundedReceiver, channel, unbounded_channel};

use context_switch::{InputModality, OutputModality};
use context_switch_core::{AudioFormat, AudioFrame, Conversation, Input, Output, Service, audio};

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv_override()?;
    tracing_subscriber::fmt::init();
    context_switch::install_tls_crypto_provider();

    // Keep an output sink alive so Bluetooth headsets (e.g. AirPods) can switch to a
    // bidirectional profile before microphone capture starts.
    let _output_sink = DeviceSinkBuilder::open_default_sink().ok();

    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .expect("Failed to get default input device");
    let input_config = device
        .default_input_config()
        .expect("Failed to get default input config");

    println!("Audio device input config: {input_config:?}");

    let channels = input_config.channels();
    let sample_rate = input_config.sample_rate();
    let input_format = AudioFormat::new(channels, sample_rate);
    let output_format = AudioFormat::new(1_u16, 16_000_u32);

    let (input_sender, input_receiver) = channel(256);

    // Create and run the input stream
    let stream = device
        .build_input_stream(
            &input_config.into(),
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                let samples = audio::into_i16(data);
                let frame = AudioFrame {
                    format: input_format,
                    samples,
                };
                if input_sender.try_send(Input::Audio { frame }).is_err() {
                    println!("Failed to send audio data")
                }
            },
            move |err| {
                eprintln!("Error occurred on stream: {err}");
            },
            // timeout
            Some(Duration::from_secs(1)),
        )
        .expect("Failed to build input stream");

    stream.play().expect("Failed to play stream");

    let recognition_language = "de-DE";
    let target_language = "en-US";

    let service = AzureTranslate;
    // TODO: clarify how to access configurations.
    let params = azure::translate::Params {
        endpoint: env::var("AZURE_ENDPOINT")
            .ok()
            .or_else(|| env::var("AZURE_HOST").ok()),
        region: Some(env::var("AZURE_REGION").expect("AZURE_REGION undefined")),
        subscription_key: env::var("AZURE_SUBSCRIPTION_KEY")
            .expect("AZURE_SUBSCRIPTION_KEY undefined"),
        recognition_language: recognition_language.into(),
        target_language: target_language.into(),
        target_voice: None,
    };

    let (output_sender, output_receiver) = unbounded_channel();

    let conversation = Conversation::new(
        InputModality::Audio {
            format: input_format,
        },
        [
            OutputModality::Audio {
                format: output_format,
            },
            // OutputModality::Text,
            // OutputModality::InterimText,
        ],
        input_receiver,
        output_sender,
    );

    let mut conversation = service.conversation(params, conversation);

    let playback_task = setup_audio_playback(output_format, output_receiver).await;

    // Spawn audio playback task
    let mut playback_handle = tokio::spawn(playback_task);

    select! {
        // Drive conversation
        r = &mut conversation => {
            // When conversation ends, wait for playback to complete before returning.
            let _ = playback_handle.await;
            r?
        }

        // Drive playback
        r = &mut playback_handle => {
            r?
        }

    }

    Ok(())
}

enum AudioCommand {
    PlayFrame(AudioFrame),
    Clear,
    Stop,
}

async fn setup_audio_playback(
    format: AudioFormat,
    mut output: UnboundedReceiver<Output>,
) -> impl std::future::Future<Output = ()> {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();

    // Spawn a dedicated audio thread
    let playback_thread = thread::spawn(move || {
        let sink_handle = DeviceSinkBuilder::open_default_sink().unwrap();
        let player = Player::connect_new(sink_handle.mixer());
        // Keep frames in one source so Rodio's resampler preserves its state between frames.
        // Appending each frame separately resets it at every frame boundary, causing clicks.
        player.append(StreamingFrameSource {
            frames: VecDeque::new(),
            receiver: cmd_rx,
            sample_rate: format.sample_rate,
            channels: format.channels,
        });
        player.sleep_until_end();
    });

    // Create async task to forward frames to the audio thread

    async move {
        while let Some(output) = output.recv().await {
            match output {
                Output::ServiceStarted { .. } => {}
                Output::Audio { frame } => {
                    if cmd_tx.send(AudioCommand::PlayFrame(frame)).is_err() {
                        break;
                    }
                }
                Output::Text {
                    is_final,
                    text,
                    language,
                    speaker,
                } => {
                    println!("Text ({is_final}, {language:?}, speaker: {speaker:?}): {text}");
                }
                Output::RequestCompleted { .. } => {}
                Output::ClearAudio => {
                    if cmd_tx.send(AudioCommand::Clear).is_err() {
                        break;
                    }
                }
                Output::ServiceEvent { .. } | Output::BillingRecords { .. } => {}
            }
        }
        let _ = cmd_tx.send(AudioCommand::Stop);
        // TODO: this may block!
        let _ = playback_thread.join();
    }
}

struct StreamingFrameSource {
    frames: VecDeque<f32>,
    receiver: std::sync::mpsc::Receiver<AudioCommand>,
    sample_rate: u32,
    channels: u16,
}

impl Iterator for StreamingFrameSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        loop {
            match self.receiver.try_recv() {
                Ok(AudioCommand::PlayFrame(frame)) => {
                    self.frames.extend(audio::from_i16(frame.samples))
                }
                Ok(AudioCommand::Clear) => self.frames.clear(),
                Ok(AudioCommand::Stop) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }

            if let Some(sample) = self.frames.pop_front() {
                return Some(sample);
            }

            match self.receiver.recv() {
                Ok(AudioCommand::PlayFrame(frame)) => {
                    self.frames.extend(audio::from_i16(frame.samples))
                }
                Ok(AudioCommand::Clear) => {}
                Ok(AudioCommand::Stop) | Err(_) => return None,
            }
        }
    }
}

impl Source for StreamingFrameSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> NonZeroU16 {
        NonZeroU16::new(self.channels).expect("channels must be non-zero")
    }

    fn sample_rate(&self) -> NonZeroU32 {
        NonZeroU32::new(self.sample_rate).expect("sample rate must be non-zero")
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}
