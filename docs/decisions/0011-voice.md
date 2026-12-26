# 0011: Voice

Date: 2026-12-26

| Choice | Reason |
|---|---|
| Speech goes through model servers, with the roles `transcription` and `speech` | The same endpoints, keys, and fallbacks as for other models, on this Mac or elsewhere. Every client gets it without models of its own |
| What is being said is transcribed again and again as it grows, one request at a time | `/audio/transcriptions` takes whole recordings, and nearly every server has it. Few have a streaming API, and those differ. A slow model only means fewer updates |
| Loudness decides what is speech, and a pause of 0.7 seconds ends it | Needs no model. Silence is never sent, as models make up words for it |
| A WebSocket for the microphone, plain HTTP for speech | Sound and text go both ways at once in one, and only one way in the other, which any player can open |
| Speech follows the saved events of a run | It can start late, and an interruption does not end the answer |
| 24 kHz samples without a header from the model | Sentences can follow each other without gaps or decoding |
| Pronunciations are respellings, not a phonetic alphabet | The API takes only text, and each model has its own way with phonemes, if any |
| The assistant saves how a word is said freely, but asks before saving what is misheard | The second rewrites what the user says from then on, and something it read could be behind it |

## Known limits
- Requests for speech do not wait in the queue of chats, nor count towards `max_concurrent`.
- In a noisy room, or with music, pauses may not be found. Speech is then cut every 25 seconds, maybe within a word.
- The echo of the assistant's own voice has to be removed by the client.
- One dictionary for all profiles, with at most 200 words. Transcription is told of the first 500 or so characters of them, last changed first.
- Uploaded audio files are not transcribed.
