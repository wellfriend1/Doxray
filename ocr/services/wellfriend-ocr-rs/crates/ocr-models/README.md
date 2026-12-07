# ocr-models

Internal engineering doc. The OCR model layer from
`docs/ocr/rust-engine-plan.md` §5: stages ask for a **role**; the route table
picks the model; the engine runs it with limits, retries, a budget and a
cache. Model keys and provider names never reach users (architecture §7.2).

## Layout

| Module | Owns |
|---|---|
| `types` | `ModelRequest`, `ModelResult`, `ModelDescriptor`, prices, batch handles |
| `model` | the `VisionModel` trait, request checks, shared result assembly |
| `adapters::{anthropic, openai_compatible, gemini, bedrock, http_template, mock}` | one attempt per call on the wire |
| `http` | the shared HTTPS client: per-adapter host allowlist, timeouts, size cap, no redirects, no env proxy |
| `secrets` | key files: absolute path, not a symlink, mode `0600`/`0400`, format check (same as the tools worker) |
| `output` | JSON parsing and schema validation for every provider |
| `routing` | `RouteTable`: (role, tier, tenant) → cascade / ensemble / shadow steps, JSON config, validation |
| `scheduler` | token buckets, AIMD limiter, circuit breaker, retry policy, DRR fairness, cost guard, response cache |
| `engine` | `Engine::run_role` / `run_step` / `run_ensemble` / batches; wires everything together |

## Adding a model

1. **Descriptor.** Build a `ModelDescriptor` (start from
   `ModelDescriptor::generic(key, provider, provider_model)` or copy
   `claude_haiku_5_5()`). Set at least:
   - `key` as `provider/model` (internal only);
   - `structured_output` (`native_json_schema`, `json_mode` or `prompt_only`);
   - `thinking` (`none`, `always_on`, or `disable_up_to(effort)`);
   - `max_image_long_edge`, `max_images_per_request`, `max_image_bytes`;
   - `max_output_tokens`, `context_tokens`;
   - `price` in micro-USD per million tokens, with one tier per prompt-size
     band and `batch_percent`;
   - `limits` (rpm, input/output tpm, max concurrency). The scheduler
     corrects them from response headers.
2. **Adapter.** Pick one:
   - **An existing protocol.** Construct the adapter with its config.
     - `OpenAiCompatibleModel` covers OpenAI, vLLM, Ollama, LM Studio and
       OpenRouter. Set `base_url`, an optional key file and
       `max_tokens_field`.
     - `GeminiModel` and `BedrockModel` need a key file. For Bedrock it is
       JSON: `access_key_id`, `secret_access_key` and optional
       `session_token`.
   - **No code.** Write an `HttpTemplateConfig`:
     - the endpoint, and auth as header + prefix + key file;
     - the request template with `{{system}}`, `{{prompt}}`,
       `{{images_b64[]}}` or `{"$each_image": …}`, `{{schema}}`,
       `{{max_tokens}}` and `{{model}}`;
     - JSON pointers for the output, the stop reason and usage;
     - a `stop_map`.

     Placeholders are substituted in one pass, so page text is never
     re-expanded.
   - **A new protocol.** Add `adapters/<name>.rs` implementing
     `VisionModel`:
     - Use `HttpClient` (never a bare reqwest client), and `check_request`
       before sending.
     - Return results through `model::assemble`. It prices the call and
       validates the output.
     - Make exactly one attempt; retries belong to the engine.
     - Map stop reasons to `complete | truncated | refused`, and errors
       through `HttpResponse::error`.
     - Add recorded fixtures under `tests/fixtures/<name>/` and contract
       tests in `tests/` for: success, structured output, truncation,
       refusal and a 429.
3. **Register.** `Engine::builder().model(Arc::new(model))`. Keys must be unique.
4. **Route row.** Add a step to the route JSON (later the `OcrModelRoute`
   table):

   ```json
   {"role": "transcribe", "tier": "standard", "mode": "cascade", "steps": [
     {"model": "anthropic/claude-haiku-5-5", "effort": "low", "thinking": "off",
      "max_output_tokens": 4000, "image_long_edge": 1568, "prompt_version": "transcribe-v1"},
     {"model": "newprov/new-model", "effort": "low", "thinking": "adaptive",
      "max_output_tokens": 4000, "image_long_edge": 1568, "prompt_version": "transcribe-v1",
      "shadow": {"sample_rate": 0.05}}
   ]}
   ```

   - Without `shadow`, the step is the next cascade level.
   - With `shadow`, it runs on a deterministic 5% of requests. Its output
     goes to the `ShadowSink` and is never returned or charged.
   - `mode: "ensemble"` runs every non-shadow step in parallel.

   `RouteTable::from_json` checks the structure: version 1, a standard
   default for every role, no duplicates, and sane steps.
   `Engine::replace_routes` checks every step against the registered
   descriptors (limits, and whether thinking can be off at that effort)
   before swapping, so a bad row never goes live.

## Rules the code enforces

- Claude requests never carry `temperature`, `top_p`, `top_k` or an
  assistant prefill.
- Thinking `off` on Haiku 5.5 is allowed only at effort `high` or below.
- The system prompt is marked `cache_control: ephemeral`.
- Images larger than the route step's `image_long_edge` (or the model's
  limit) are refused before sending. The raster stage scales to the step's
  edge, which defaults to 1568.
- Retries:
  - rate limit, overload, 5xx and timeouts: jittered exponential backoff,
    honouring `retry-after` up to 60 s, at most 3 retries;
  - invalid JSON or a schema mismatch: one retry with the error appended as
    a user note;
  - truncation: one retry with double `max_tokens`;
  - refusal: no retry. The caller escalates with `run_role(.., escalation + 1)`.
- `CostGuard` checks the worst-case cost before every attempt. Re-reads and
  repairs are capped at 30% of first-pass spend.
- Batch custom ids are mapped to opaque `r0..rN` provider ids, so job data
  never reaches the provider and any id format works.
- Keys and image bytes never appear in `Debug` output or error details.

## Tests

`cargo test -p ocr-models` runs everything offline. Adapter tests replay
the fixtures in `tests/fixtures/` from a scripted server on 127.0.0.1.
These fixtures are hand-written from each provider's documented response
shape, not captured from live traffic.

The live smoke test is `#[ignore]`d. To run it:

```text
WELLFRIEND_OCR_ANTHROPIC_API_KEY_FILE=/path/to/0600.key \
  cargo test -p ocr-models --test live_anthropic -- --ignored --nocapture
```
