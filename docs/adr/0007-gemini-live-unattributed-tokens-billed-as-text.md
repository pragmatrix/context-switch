# ADR 0007: Gemini Live tokens without a modality are billed as text

Date: 2026-12-15
Status: Accepted, implemented

## Context

`google-dialog` turns every Gemini Live `usageMetadata` report into billing
records split by modality. It used to take the counts only from the
per-modality details (`promptTokensDetails`, `responseTokensDetails`), assuming
that they add up to `promptTokenCount` and `responseTokenCount`.

Three recorded `gemini-3.8-live` sessions on 2026-12-15 showed that they do not.
Each session sent three text turns with audio output, once with the `get_time`
tool declared, once with a forced call of that tool, and once without tools.
The recordings showed:

- Gemini sends one report per generation, on the message carrying
  `turnComplete`. A function call is a generation of its own and gets its own
  report. The counts are not running totals.
- In all ten reports `totalTokenCount` equals `promptTokenCount +
  thoughtsTokenCount + responseTokenCount`. `toolUsePromptTokenCount` and its
  details never appeared, not even in the session with a function call.
- The prompt details fell 20 to 105 tokens short of `promptTokenCount`, up to
  about 10% on these short turns. Declaring `get_time` added exactly 33 tokens
  to that shortfall on every turn. Without tools, about 20 tokens on the first
  turn and about 15 more per turn stayed unexplained.
- The function call's 14 response tokens came with no `responseTokensDetails`.
- The prompt's `AUDIO` detail grew on every turn by exactly the previous
  generation's audio output, so the audio counts explain all audio tokens.

The Live API reference
(<https://aistudio.google.com/api-reference/live>, `LiveUsageMetadata`) does
not say how the details relate to the totals.

## Decision

`usage_records` in `services/google-dialog/src/client.rs` bills the tokens of
`promptTokenCount` and `responseTokenCount` that no modality detail accounts
for as `tokens:input:text` and `tokens:output:text`. The billing records then
add up to `totalTokenCount`.

Text is the modality that fits the evidence. The tool declaration and the
function call are text, and the audio details already explain all audio tokens.

## Considered options

- **Bill the unexplained tokens as audio.** This would cost four times the text
  rate for input and nearly three times for output, while the recordings show
  that no audio tokens are missing from the details.
- **Bill them under a record of their own, such as `tokens:input:unattributed`.**
  Google's price list has no rate for such tokens, so every billing consumer
  would have to map the record to a text or audio rate anyway.
- **Keep billing only the details.** This undercounts every turn and drops the
  output tokens of every function call.

## Consequences

The origin of the roughly 15 unexplained tokens per turn without tools is still
unknown. If Google starts attributing them to a modality, the details absorb
them and the remainder shrinks to zero without a code change.

`usage_records` still subtracts the tool-use details from the prompt details,
on the assumption that tool tokens are part of the prompt. The recordings
cannot confirm this, because 3.8 never reported tool-use tokens.

## Records observed with 3.8

Consumers receive only the records that are not zero. In the recordings,
`tokens:input:audio`, `tokens:input:text`, `tokens:output:audio`, and
`tokens:thoughts` were non-zero in every report. The other records were zero:

| Record | Observed |
|---|---|
| `tokens:input:audio:cached`, `tokens:input:text:cached` | Always zero, because 3.8 never sent `cacheTokensDetails`. |
| `tokens:input:audio:tool`, `tokens:input:text:tool` | Always zero, because 3.8 never sent `toolUsePromptTokensDetails`, not even for a function call. |
| `tokens:output:text` | Zero except for a function call, whose response tokens this decision bills here. The sessions requested audio responses. |

These are observations from ten reports in three short sessions with text
input, not a guarantee from Google. Audio input, transcription, and long or
resumed sessions were not recorded, and Google may start caching the context
that every generation reads again.
