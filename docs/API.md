# HTTP interface

The page uses this. The Rust types in `src/api.rs` are the same thing; keep both in step.
Everything is JSON. Times are milliseconds since 1970, sizes are bytes, rates are per second.

| Request | Answer |
|---|---|
| `GET /` | the page; `/app.css` and `/app.js` belong to it |
| `GET /api/state` | `State`: everything except the history |
| `GET /api/channels/{id}/history` | `{"readings": [[time, waiting, sent_rate, received_rate], …]}`, oldest first, at most 60 |
| `GET /api/channels/{id}/next` | `{"message": null}` or `{"message": {size, message_type, sender_pid, text, is_hex, is_escaped, is_cut}}` |
| `POST /api/channels/{id}/grow` with `{"capacity": 4096}` | `{"capacity": 4096}` |

`next` and `grow` answer 404 if the number has passed to a channel with another name since the last
reading.

An error is `{"error": "a sentence for people"}` with status 400, 403, 404, 405, 409, 413, 500 or 503.

Every request needs a `Host` that names this machine (`localhost`, `127.0.0.1` or `[::1]`, any port).
A `POST` also needs `Content-Type: application/json` and the header `X-DMXP-WebUI: 1`; if it has an
`Origin`, that must be the page's own.

`GET /api/state`:

```json
{
  "region": "trio-test", "status": "ok", "problem": null,
  "read_at_ms": 1798650117000, "interval_s": 15, "changes": false, "contents": false,
  "size": 134217728, "used": 10276044,
  "channels": [
    {"id": 20, "name": "metrics", "capacity": 1024, "in_old_ring": 0, "head": 4354, "tail": 5205,
     "sent_rate": 0.8, "received_rate": 0.0, "net_rate": 0.86, "grew_by": 103, "quiet": false,
     "lost": 0, "repaired": 0, "corrupt": 0}
  ],
  "programs": [
    {"pid": 4108, "name": "metrics-agent", "state": "alive", "started_ms": 1798646917000,
     "sends": [20], "receives": []}
  ],
  "store": {"chunk": 33554432, "max": 32, "live": 9, "sealed": 8, "used": 253755392, "unread": 1},
  "events": [{"at_ms": 1798649212000, "kind": "left", "text": "metrics-reader left (pid 4110)", "channel": null}]
}
```

- `status`: `ok`, `waiting` (no such region yet) or `unreachable` (the rest is from the last reading that
  worked).
- `name` of a channel: the one that it has in the region, or else the one in the names file, or else
  null. `name` of a program: null if the system doesn't tell.
- Names come from other programs and can hold any text. In the `text` of an event, a name that isn't
  ASCII stands between the invisible characters U+2068 and U+2069, so that text from right to left
  stays in its place.
- `sent_rate` and `received_rate` are null until there are two readings.
- `tail - head` messages wait. After a growth, `in_old_ring` of them are still in the ring from before,
  and are received first. The others take up slots of the `capacity`.
- `state` of a program: `alive`, `dead` or `unknown`.
- `kind` of an event: `joined`, `left`, `crashed`, `full`, `lost`, `repaired`, `grown`, `created`, `removed`.
  `channel` is null if the event is about no channel, or if another channel has its number now.
