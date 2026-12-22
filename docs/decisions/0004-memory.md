# 0004: Memory, profiles, and tools

Date: 2026-12-22

| Choice | Reason |
|---|---|
| pgvector is added by `secret onboard` or `secret init-db`, not by a migration | Only a superuser may add it, and Secret's own roles are not superusers |
| Vectors are compared exactly, with `halfvec` and no HNSW index | An approximate index applies the user and profile filter after searching, so it can miss results. Exact search over 50,000 pieces of 1024 numbers took about 0.2 s here; `search_time_with_a_large_memory` measures it. It also allows models of any size side by side |
| Keyword search uses Postgres's `simple` dictionary | It treats all languages alike. Common English words are left out of queries |
| Keyword and vector results are merged by rank (reciprocal rank fusion) | Their scores cannot be compared directly |
| If the embedding or reranking model fails, search goes on without it | An answer with less memory is better than none |
| A new embedding model takes over only when it has read everything | Until then the old one is searched, so vectors of two models are never mixed and there is no gap |
| Embedding takes a turn in the queue, behind every chat | It uses the same GPU |
| Past chats are indexed as question and answer together | An answer alone often does not say what it is about |
| Recalled memories go in front of the user's message, not in the system prompt | The start of the prompt stays the same, so model servers can reuse their work on it |
| Recalled text is marked as information, not instructions | It can come from documents and web pages. This lowers the risk but does not remove it, so nothing the memory tools do is final |
| The assistant's deletions only retire a memory | The user can restore it. Only the user deletes for good |
| `update_memory` adds a new memory and marks the old one superseded | Nothing contradictory stays active, and history is kept. Finding contradictions is up to the model: saving a fact shows it the most similar ones |
| Core memory keeps every version | Both the user and the assistant can change it |
| A chat's profile and memory mode are fixed | Moving a chat would carry what it says into another profile's memory |
| A profile with chats is deleted only together with them | They would otherwise become global |
| Tools are offered natively, and as text if the server refuses | Models are assumed to support tools until then. Remove `tools` from a model's capabilities to always use text |
| Tool arguments are checked with `jsonschema` | Maintained, and used without its network features. Mistakes are explained to the model |
| A tool call without an output is reported to the model as interrupted | It is never run again by itself |

## Known limits
- Documents are plain text. PDF and other formats come with files in milestone 6.
- Keyword search does not find words inside text written without spaces, such as Chinese or Japanese. An embedding model does.
- While a new embedding model is being prepared, newly added text is found by its words only.
- `memory.min_similarity_percent` suits some embedding models better than others. `GET /v1/memories/search` shows its effect.
- Models that want a prefix in front of queries or documents get none, which makes them a little less accurate.
- A server that ignores tools instead of refusing them leaves the model unaware of them. Remove `tools` from its capabilities.
- Profiles do not choose skills or MCP servers yet. Those come in milestone 6.
- Summaries leave out what tools returned.
