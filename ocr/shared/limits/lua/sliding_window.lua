-- Wellfriend unified rate limiter: sliding window counter.
-- estimate = cur + prev * (1 - elapsed / W), evaluated in exact integers
-- scaled by W: cur * W + prev * (W - elapsed) + cost * W <= limit * W.
-- KEYS[1]  state hash {w = window index floor(now / W), c = current, p = previous}
-- KEYS[2]  optional legacy fixed-window counter; seeds a missing state so a
--          switch from fixed-window never hands out a fresh budget
-- ARGV     limit, windowMs, cost, nowMs ("" = Redis TIME)
-- Returns  {allowed, retryAfterMs, remaining, resetMs}
-- Denied attempts do not count. retryAfterMs is the earliest millisecond at
-- which the same cost is admitted if nothing else arrives.
local function num(value)
  if value == false or value == nil then return nil end
  local n = tonumber(value)
  if n == nil or n ~= n or n == math.huge or n == -math.huge then error('RATE_STATE_INVALID') end
  return n
end
local limit, window, cost = tonumber(ARGV[1]), tonumber(ARGV[2]), tonumber(ARGV[3])
local now = tonumber(ARGV[4])
if not now then
  local clock = redis.call('TIME')
  now = tonumber(clock[1]) * 1000 + math.floor(tonumber(clock[2]) / 1000)
end
local idx = math.floor(now / window)
local state = redis.call('HMGET', KEYS[1], 'w', 'c', 'p')
local w, cur, prev = num(state[1]), num(state[2]), num(state[3])
if w == nil and cur == nil and prev == nil then
  w, cur, prev = idx, 0, 0
  if #KEYS > 1 then
    local legacy = num(redis.call('GET', KEYS[2]))
    if legacy then cur = math.min(math.max(math.floor(legacy), 0), limit) end
  end
elseif w == nil or cur == nil or prev == nil then
  error('RATE_STATE_INVALID')
end
local elapsed
if w == idx then
  elapsed = now - idx * window
elseif w == idx - 1 then
  prev, cur = cur, 0
  elapsed = now - idx * window
elseif w > idx then
  -- The clock moved backwards: stay in the stored window at full weight.
  idx = w
  elapsed = 0
else
  prev, cur = 0, 0
  elapsed = now - idx * window
end
local used = cur * window + prev * (window - elapsed)
local allowed, retry = 0, 0
if used + cost * window <= limit * window then
  allowed = 1
  cur = cur + cost
  used = used + cost * window
elseif cur + cost <= limit then
  retry = (window - elapsed) - math.floor(((limit - cost - cur) * window) / prev)
else
  retry = (window - elapsed) + window - math.floor(((limit - cost) * window) / cur)
end
if allowed == 0 and retry < 1 then retry = 1 end
redis.call('HSET', KEYS[1], 'w', idx, 'c', cur, 'p', prev)
redis.call('PEXPIRE', KEYS[1], (idx + 2) * window - now)
local remaining = math.max(0, math.floor((limit * window - used) / window))
local reset = window - elapsed
if allowed == 0 then reset = retry end
return {allowed, retry, remaining, reset}
