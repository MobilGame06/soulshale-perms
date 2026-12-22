# 06 - LuckPerms web editor protocol (as implemented by the LuckPerms plugin and the hosted editor)

Status: research, read-only. Every fact below was taken from the upstream source files listed in section 0, unless marked UNVERIFIED.
Line numbers refer to the raw files at the `master` branch of the repositories as downloaded during this research. The file paths are repository-relative.

---

## 0. Sources read

| Id | Repository / URL | Purpose |
|---|---|---|
| S1 | https://github.com/LuckPerms/LuckPerms (Java plugin, MIT) | plugin side: upload, socket, applyedits |
| S2 | https://github.com/LuckPerms/LuckPermsWeb (editor frontend, Vue, MIT) | editor side: load, sign, socket, save |
| S3 | https://github.com/lucko/bytebin (paste/storage service, MIT) | upload/download HTTP service |
| S4 | https://github.com/lucko/bytesocks (WebSocket relay, MIT) | channel relay service |
| S5 | https://luckperms.net/wiki/Web-Editor | user-facing wiki page: NOT READABLE (see section 9) |

Plugin-side files (S1, all under `common/src/main/java/me/lucko/luckperms/common/`):
- `webeditor/WebEditorRequest.java` (payload build, gzip encode)
- `webeditor/WebEditorResponse.java` (applyedits / change apply)
- `webeditor/WebEditorSession.java` (open, upload, follow-up session)
- `webeditor/socket/WebEditorSocket.java` (socket wiring, signing, trust, keepalive)
- `webeditor/socket/SignatureAlgorithm.java` (key and signature algorithm)
- `webeditor/socket/SocketMessageType.java` (message type ids)
- `webeditor/socket/listener/WebEditorSocketListener.java` (frame parsing and verification)
- `webeditor/socket/listener/HandlerHello.java`, `HandlerChangeRequest.java`, `HandlerPing.java`, `HandlerConnected.java`
- `webeditor/store/WebEditorSessionMap.java`, `WebEditorStore.java`, `WebEditorKeystore.java`, `RemoteSession.java`
- `http/BytebinClient.java`, `http/BytesocksClient.java`, `http/AbstractHttpClient.java`
- `commands/misc/EditorCommand.java` (`/lp editor`), `commands/misc/ApplyEditsCommand.java` (`/lp applyedits`)
- `node/utils/NodeJsonSerializer.java`, `context/serializer/ContextSetJsonSerializer.java`
- `config/ConfigKeys.java` (default URLs)
- `plugin/AbstractLuckPermsPlugin.java` (client construction and user agents)
- `standalone/src/test/java/me/lucko/luckperms/standalone/WebEditorIntegrationTest.java` (end-to-end test, used as a reference for the expected HTTP behaviour)

Editor-side files (S2): `src/util/session.js`, `src/socket/ws.js`, `src/socket/worker.js`, `src/store/index.js`, `src/router.js`, `config.json`.

Service files (S3, S4): `PostHandler.java`, `ExpiryHandler.java`, `Configuration.java`, `README.md` (bytebin); `CreateHandler.java`, `Channel.java`, `ConnectHandler.java` (bytesocks).

---

## 1. URLs, methods, headers

### 1.1 Defaults (S1 `config/ConfigKeys.java`)

| Config key | Default | Line |
|---|---|---|
| `bytebin-url` (`BYTEBIN_URL`) | `https://usercontent.luckperms.net/` | 801 |
| `bytesocks-url` (`BYTESOCKS_URL`) | `https://usersockets.luckperms.net/` | 806 |
| `web-editor-url` (`WEB_EDITOR_URL_PATTERN`) | `https://luckperms.net/editor/` | 811 |
| `editor-lazily-generate-key` | `false` | 796 |

Editor frontend defaults (S2 `config.json`): `bytebinUrl: https://usercontent.luckperms.net/`, `bytesocksUrl: wss://usersockets.luckperms.net/`, `apiUrl: https://metadata.luckperms.net/`, `selfHosted: false`.

### 1.2 URLs the user opens

- The plugin prints `web-editor-url + <code>` (S1 `WebEditorSession.java` `createInitialSession`, line 135-136). With the default config this is `https://luckperms.net/editor/<code>`.
- The editor route is `/editor/:id` (S2 `src/router.js` lines 22-29). `/editor` with no id is the home page.
- The editor refuses codes whose first character is `?` or `#` (S2 `store/index.js` `getEditorData`, lines around 554-558 in the file: "Unsupported version"). Those prefixes are the legacy URL forms.
- The "verbose" and "treeview" routes (`/verbose/:id`, `/treeview/:id`, router lines 32-47) load the same bytebin data read-only (S2 `getVerboseData`, `getTreeData`). They are not part of the apply flow.

### 1.3 Upload to bytebin (plugin -> bytebin) - the only mandatory HTTP call

From S1 `http/BytebinClient.java` `postContent` (lines 88-109):
- Method: `POST`
- URL: `<bytebin-url>` with a trailing `/` ensured, then `post`. Example: `POST https://usercontent.luckperms.net/post`
- Headers:
  - `Content-Type: application/json; charset=utf-8` (passed in as `AbstractHttpClient.JSON_TYPE`, S1 `WebEditorSession.java` line 205; constant defined in `http/AbstractHttpClient.java` line 37)
  - `Content-Encoding: gzip`
  - `User-Agent: luckperms/editor` (the client user agent is `luckperms` from `AbstractLuckPermsPlugin` and the suffix `editor` is appended in `postContent`, S1 `plugin/AbstractLuckPermsPlugin.java` construction of `BytebinClient(..., "luckperms")`)
- Body: the JSON payload, gzip-compressed (S1 `WebEditorRequest.encode()`, lines 101-109, using `GZIPOutputStream` and UTF-8).
- Response: the key is read from the `Location` header (S1 `BytebinClient.java` line 103). If `Location` is missing the plugin throws `IllegalStateException("Key not returned")`.
- Response body: the server also returns JSON `{"key": "<code>"}` (S3 `README.md`, "Write" section; S3 `PostHandler.java` line 205 sets `Location`, line 210 sets it again for the other branch). The plugin uses only the header.
- Failure: any non-success status is `UnsuccessfulRequestException`; the plugin prints the HTTP code (S1 `WebEditorSession.uploadRequestData`, lines 200-215).

Read of an uploaded document (plugin and editor):
- `GET <bytebin-url><code>`, with `User-Agent: luckperms` for the plugin (S1 `BytebinClient.getJsonContent`, lines 122-141) and the browser default for the editor (S2 `store/index.js` `getEditorData`, lines around 568-569: `axios.get(`${baseUrl}${sessionId}`)`).
- The response body is the raw JSON stored at upload time.

### 1.4 Socket channel (optional) - bytesocks

From S1 `http/BytesocksClient.java` `createSocket` (method body) and S4 `CreateHandler.java` lines 81-82:
1. `POST <bytesocks-url>create` with `User-Agent: luckperms/editor`. The server must return HTTP `201` (S1 checks `response.code() != 201`).
2. The channel id is the `Location` response header (S4 `CreateHandler.java` line 82 sets `Location` to the id; body is `{"key":"<id>"}`, line 87-ish). The plugin requires the `Location` header (`Objects.requireNonNull`).
3. The plugin opens `wss://` (or `ws://` if the base is `http://`) + `<bytesocks-url host>` + `<channel id>`, with the same `User-Agent` (S1 `BytesocksClient` constructor converts `https://` to `wss://`).
- Creation is rate-limited per IP (S4 `CreateHandler.java` line 61, `TOO_MANY_REQUESTS`).
- A channel with no sockets after 5 minutes is removed (S4 `Channel.java` line 135).
- A message from one socket is forwarded to all other sockets in the channel (S4 `Channel.java` `onMessage`, lines 202-227). The relay does not interpret or verify messages.
- Connecting to an unknown channel returns `400 Cannot connect to channel` (S4 `ConnectHandler.java` lines 53-56).

The editor connects to the same channel with `new WebSocket(<bytesocksUrl><channelId>)` after converting `https:` to `wss:` (S2 `src/socket/worker.js` lines 99-111).

---

## 2. Upload payload (plugin -> bytebin): exact schema

Built by `WebEditorRequest.generate` (S1 `webeditor/WebEditorRequest.java` lines 129-151) and `createJsonPayload` (lines 153-167). Serialised with Gson and gzip-compressed (lines 101-109).

### 2.1 Top-level keys

| Key | Type | Always present | Source |
|---|---|---|---|
| `metadata` | object | yes | `formMetadata`, lines 170-180 |
| `permissionHolders` | array of holder objects | yes | `formPermissionHolder`, lines 182-188 |
| `tracks` | array of track objects | yes (may be empty) | `formTrack`, lines 190-195 |
| `knownPermissions` | array of strings | yes | `plugin.getPermissionRegistry().rootAsList()`, line 166 |
| `potentialContexts` | object (context set) | yes | `ContextSetJsonSerializer.serialize`, line 167 |
| `socket` | object | only when the live socket is open | `WebEditorSocket.appendDetailToRequest`, lines 110-120 (added in `createInitialSession`, `WebEditorSession.java` line 126) |

There is no `sessionId` key in the upload. The session id used later is the bytebin code of this upload (see section 4.1).

### 2.2 `metadata`

```
metadata: {
  commandAlias: string,        // label used in the command, e.g. "lp"
  uploader: { name: string, uuid: string },   // sender.getNameWithLocation(), sender UUID
  time: number,                // System.currentTimeMillis(), epoch milliseconds
  pluginVersion: string,       // bootstrap version
  platform: string             // bootstrap type friendly name
}
```
Source: `formMetadata`, lines 170-180 (`uploader` at 173-176).

### 2.3 `permissionHolders[]`

Each element (lines 182-188):
```
{
  type: string,          // holder.getType().toString(); the editor and response parser use "user" or "group" (see note)
  id: string,            // holder.getIdentifier().getName(): group name, or user UUID string
  displayName: string,   // holder.getPlainDisplayName()
  nodes: [ NODE ]        // NodeJsonSerializer.serializeNodes(data), see 2.5
}
```
Note: VERIFIED in a second pass. `holder.getType().toString()` is `HolderType.toString()` (S1 `model/HolderType.java`), which returns `name().toLowerCase(Locale.ROOT)` for the constants `USER` and `GROUP`. So the upload values are exactly `"user"` and `"group"`, matching the response parser (S1 `WebEditorResponse.java` line 144) and the editor (S2 `store/index.js` `saveData`).

Holders included: all groups, plus users (online, and up to 500 offline users when the `all` or `users` type is used). Source: `EditorCommand.execute` (`commands/misc/EditorCommand.java` lines 237-246) and `WebEditorRequest.includeMatchingUsers` (`MAX_USERS = 500`, line 75).

### 2.4 `tracks[]`

```
{ type: "track", id: string /* track name */, groups: [ string ] /* ordered group names */ }
```
Source: `formTrack`, lines 190-195.

### 2.5 Node serialisation (`NodeJsonSerializer.serializeNode`, S1 `node/utils/NodeJsonSerializer.java` lines 49-62)

```
{
  type: string,          // node.getType().name().toLowerCase(Locale.ROOT), VERIFIED list below
  key: string,           // node.getKey(), e.g. "essentials.fly"
  value: boolean,        // node.getValue()
  expiry?: number,       // epoch SECONDS, only if the node is temporary (line 58)
  context?: { [k: string]: string | string[] }   // only if the node has contexts (line 62)
}
```
The `metadata.inheritanceOrigin` branch exists but is only used when `includeInheritanceOrigin` is true, which the upload does not use (line 92-ish, `serializeNodes` passes `false`).

Node types, VERIFIED in a second pass against `api/src/main/java/net/luckperms/api/node/NodeType.java` and the `serializeNode` line `attributes.addProperty("type", node.getType().name().toLowerCase(Locale.ROOT))`. The constants that `Node#getType()` can return are `PERMISSION`, `REGEX_PERMISSION`, `INHERITANCE`, `PREFIX`, `SUFFIX`, `META`, `WEIGHT` and `DISPLAY_NAME`, so the strings are `permission`, `regex_permission`, `inheritance`, `prefix`, `suffix`, `meta`, `weight` and `display_name`. (`CHAT_META` and `META_OR_CHAT_META` are abstract and never returned.) `deserializeNode` ignores `type` and builds the node from `key` with `NodeBuilders.determineMostApplicable(key)`, so the key format decides what a node means when it comes back; the upload `type` is only a hint for the editor. The key formats `group.<name>`, `prefix.<weight>.<text>`, `suffix.<weight>.<text>`, `meta.<key>.<value>`, `weight.<n>` and `displayname.<text>` are not part of the files above and were not re-read; the Soulshale Perms node model uses them as designed.

Context set serialisation (`ContextSetJsonSerializer.serialize`, S1 `context/serializer/ContextSetJsonSerializer.java` lines 60-76): keys are sorted; a single value is a string; multiple values are a sorted array of strings.

### 2.6 `potentialContexts`

Same context-set format as 2.5: an object mapping context key to a string or sorted string array. Built from the plugin context manager plus every context used by the nodes of the selected holders (S1 `WebEditorRequest.generate`, lines 132-136).

### 2.7 `socket` (only for live sessions, S1 `WebEditorSocket.appendDetailToRequest`, lines 110-120)

```
socket: {
  protocolVersion: number,   // 2 for ECDSA P-256 (current), 1 for RSA-4096 fallback
  channelId: string,         // bytesocks channel id
  publicKey: string          // base64 of the plugin public key, SPKI/X.509 DER
}
```

### 2.8 Example upload (reconstructed, not captured from a live server)

Values are placeholders. The node type names are verified (section 2.5); the example document itself is reconstructed, not captured from a live server.

```json
{
  "metadata": {
    "commandAlias": "lp",
    "uploader": { "name": "<console or player name>", "uuid": "00000000-0000-0000-0000-000000000000" },
    "time": 1766400000000,
    "pluginVersion": "5.x.x",
    "platform": "<platform name>"
  },
  "permissionHolders": [
    {
      "type": "group",
      "id": "vip",
      "displayName": "vip",
      "nodes": [
        { "type": "permission", "key": "essentials.fly", "value": true },
        { "type": "permission", "key": "essentials.kit.vip", "value": true, "expiry": 1766486400, "context": { "server": "survival" } },
        { "type": "inheritance", "key": "group.default", "value": true },
        { "type": "prefix", "key": "prefix.100.&a[VIP] ", "value": true }
      ]
    }
  ],
  "tracks": [
    { "type": "track", "id": "ranks", "groups": ["default", "vip"] }
  ],
  "knownPermissions": ["essentials", "essentials.fly", "essentials.kit"],
  "potentialContexts": { "server": ["survival", "creative"], "world": ["world", "world_nether"] },
  "socket": {
    "protocolVersion": 2,
    "channelId": "<bytesocks channel id>",
    "publicKey": "<base64 SPKI public key>"
  }
}
```
The `socket` block is optional (see section 7).

---

## 3. Response payload (editor -> bytebin, read by applyedits)

The editor writes its changes with `saveData` (S2 `src/store/index.js` lines 808-812 for the top-level object, about 816-840 for holder and track entries, 843 for the POST). It POSTs to `<bytebinUrl>post` through the axios helper `src/util/axios_compress.js` (the helper was not read in detail; whether it gzips the body is UNVERIFIED). The result is a new bytebin key.

### 3.1 Top-level keys (what the plugin reads)

| Key | Type | Required | Read in |
|---|---|---|---|
| `sessionId` | string | YES (plugin throws NPE if absent: `this.payload.get("sessionId").getAsString()` with no null check) | `WebEditorResponse.apply`, line 88 |
| `changes` | array | optional | lines 108-115 |
| `userDeletions` | array of strings (UUIDs) | optional | lines 116-123 |
| `groupDeletions` | array of strings (group names) | optional | lines 124-131 |
| `trackDeletions` | array of strings (track names) | optional | lines 132-139 |

The editor always sends all keys with `changes: []` and the deletion arrays (S2 `store/index.js` lines 808-812). `sessionId` is the editor's session id, which is set to the bytebin code of the document it loaded (`initEditorData(state, sessionId)`, S2 line 185-187, and `getEditorData`, line 540-551). That code is the key of the upload described in section 2, so `sessionId` in the response equals the key returned by the upload (S1 `WebEditorSessionMap.addNewSession(pasteId, request)`, `WebEditorSession.java` line 215).

### 3.2 `changes[]` entries

Dispatch (S1 `WebEditorResponse.java` `applyChange`, lines 166-177):
- `type` must be `"user"`, `"group"` or `"track"`. Any other value is logged as unknown and skipped.

Holder entries (`"user"` or `"group"`, `applyHolderChange`, lines 179-220):
```
{
  type: "user" | "group",
  id: string,     // user: UUID string (must parse, else skipped); group: group name (created if missing)
  nodes: [ { key: string, value: boolean, expiry?: number /* epoch seconds */, context?: {...} } ]
}
```
- `nodes` is required (`changeInfo.getAsJsonArray("nodes")`, line 212). Node entries are parsed by `NodeJsonSerializer.deserializeNode` (S1 lines 92-111): `key` (empty key skipped), `value` read with `getAsBoolean()`, `expiry` as seconds (`getAsLong()`), and `context`. The editor also sends a `type` field on nodes? NO: the editor's node objects contain only `key`, `value`, `expiry` (seconds, `Math.floor(ms/1000)`), and `context` (S2 `saveData`, about lines 821-826). The plugin ignores any `type` field on nodes.
- Node application (`applyNodeChanges`, lines 247-270): if the plugin still has the original upload for this session (`remoteSession.request()` not yet completed), it computes a diff against the original node list (remove the original nodes, add the new ones) and applies only that diff. Otherwise it replaces the holder's normal node set with the new nodes (`holder.setNodes(DataType.NORMAL, nodes, true)`).
- Each added or removed node is written to the action log with source `webeditor` (lines 197-206).
- The holder is saved (`StorageAssistant.save`, line 218).

Track entries (`"track"`, `applyTrackChange`, lines 271-302):
```
{ type: "track", id: string, groups: [ string ] }
```
- `groups` is required (line 289). Missing tracks are created (`createAndLoadTrack`, line 276).
- If the group list is unchanged the entry is ignored.

### 3.3 Deletions

- `userDeletions[]`: strings, each a user UUID. If the user is not loaded, the plugin deletes the player data directly (`applyUserDelete`, lines 329-351).
- `groupDeletions[]`: strings, each a group name. The default group cannot be deleted (line ~356 message `DELETE_GROUP_ERROR_DEFAULT`). Group deletion requires `checkGroup` permission (`applyGroupDelete`, lines 378-416).
- `trackDeletions[]`: strings, each a track name (`applyTrackDelete`, lines 417-440).

### 3.4 Example response (reconstructed from the parser, not captured)

```json
{
  "sessionId": "<bytebin key of the upload from section 2>",
  "changes": [
    {
      "type": "group",
      "id": "vip",
      "nodes": [
        { "key": "essentials.fly", "value": true },
        { "key": "essentials.kit.vip", "value": true, "expiry": 1766486400, "context": { "server": "survival" } },
        { "key": "group.default", "value": true }
      ]
    },
    { "type": "track", "id": "ranks", "groups": ["default", "vip"] }
  ],
  "userDeletions": [],
  "groupDeletions": [],
  "trackDeletions": []
}
```

### 3.5 Validation and apply rules (what the plugin does, and what an implementation must do)

From `WebEditorResponse.apply` (lines 87-142) and `ApplyEditsCommand` (S1 `commands/misc/ApplyEditsCommand.java`, lines 49-75):
1. `/lp applyedits <code> [--force]`: the plugin downloads the bytebin document by code (`GET`). A non-object or missing body prints "unable to read".
2. `sessionId` is looked up in the in-memory session map (`WebEditorSessionMap`, a `ConcurrentHashMap`, S1 `store/WebEditorSessionMap.java` line 35). Unknown session: refused unless `--force`. Already-completed session: refused unless `--force`. The map is not persisted, so after a server restart every session is unknown and needs `--force`.
3. Each change is applied as above, with per-holder permission checks (`ArgumentPermissions.checkModifyPerms` with `CommandPermission.APPLY_EDITS`, and `checkGroup` for groups).
4. After application the session is marked completed (`remoteSession.complete()`, line 142).
5. If nothing changed, the plugin prints "no changes".

Implementation caution: the plugin does not verify who uploaded the response document. Anyone holding the code can upload a document with that `sessionId` to bytebin, so the code and the in-memory session are the only protection in the one-shot flow.

---

## 4. Socket protocol (live mode)

### 4.1 Frame format

Every frame in both directions is a JSON text message:
```
{ "msg": "<inner JSON as a string>", "signature": "<base64 signature>" }
```
- Plugin side: `WebEditorSocket.send` (S1 lines 131-141). The signature is computed over the UTF-8 bytes of the inner string (`SignatureAlgorithm.sign`, `msg.getBytes(UTF_8)`).
- Editor side: `SocketInterface.send` signs the stringified inner message with `crypto.subtle.sign` (S2 `src/socket/worker.js` lines 31-44).
- Receive, plugin: `WebEditorSocketListener.handleMessageFrame` (lines 118-152). `msg` and `signature` must both be non-empty (line 123). The inner JSON must have `type`.
- The `hello` type bypasses signature verification (line 135), but the frame must still carry a non-empty `signature` (line 123). The editor always sends a signed frame, so a signature must be present on `hello` too.
- All other types require `verified == true`, using the public key the plugin has already trusted for this socket (lines 129-141).

### 4.2 Signature algorithm

From S1 `SignatureAlgorithm.java`:
- Protocol 2 (used by current plugin builds when the JVM supports it): ECDSA on `secp256r1` (P-256), signature `SHA256withECDSAinP1363Format` (raw r||s, not DER), public key encoded as X.509 SPKI, base64. Lines around 30-41 and 65-69 (method names `generateKeyPair`, `sign`, `verify`, `parsePublicKey`).
- Protocol 1 (fallback): RSA 4096, `SHA256withRSA`, PKCS#1 v1.5, SPKI public key. Lines around 18-29.
- The plugin selects V2 if `KeyPairGenerator("EC")` and `Signature("SHA256withECDSAinP1363Format")` are available; otherwise V1 (`SignatureAlgorithm` static block).
- Editor side (S2 `src/socket/ws.js` `CryptoHelper`, lines 40-77): protocol 2 uses WebCrypto ECDSA P-256 SHA-256; protocol 1 uses RSASSA-PKCS1-v1_5 SHA-256 with 4096-bit keys. Keys are generated in the browser and stored in `localStorage` (`editor-public-key-v2`, `editor-private-key-v2` etc.), so they are per browser.

The plugin's keypair is generated once per server (`WebEditorStore`, S1 `store/WebEditorStore.java` lines 28-38; `editor-keystore.json` in the config directory holds trusted editor keys: `WebEditorKeystore.java`).

### 4.3 Message types (S1 `socket/SocketMessageType.java`, lines 10-31)

| type | Direction | Fields | Meaning |
|---|---|---|---|
| `hello` | editor -> plugin | `nonce` (string), `sessionId` (string), `browser` (string, e.g. "Firefox on Windows"), `publicKey` (base64 SPKI) | handshake; sent from `initConnection` (S2 `worker.js` lines 182-191) |
| `hello-reply` | plugin -> editor | `nonce`, `state` in {`accepted`, `untrusted`, `rejected`, `invalid`, `trusted`} | result of hello (S1 `HandlerHello.java` lines 81-105; `trusted` from `WebEditorSocket.trustConnection`, lines 143-170) |
| `connected` | editor -> plugin | (none beyond `type`) | sent by the editor after `trusted` (S2 `worker.js` line 142-143); plugin logs "connected" (S1 `HandlerConnected`) |
| `change-request` | editor -> plugin | `code` (bytebin code of the response document) | asks the plugin to apply changes (S2 `worker.js` lines 236-238; S1 `HandlerChangeRequest.java` lines 63-65) |
| `change-response` | plugin -> editor | `state` in {`accepted`, `applied`}; on `applied` also `newSessionCode` | `accepted` sent immediately (S1 `HandlerChangeRequest.java` line 71); `applied` with the new bytebin code of the follow-up session (lines 98-99) |
| `ping` | editor -> plugin | (none) | keepalive, every 10 s (S2 `worker.js` lines 273-274) |
| `pong` | plugin -> editor | `ok: true` | reply to ping (S1 `HandlerPing.java` lines 49-55) |

Hello handshake, plugin decision tree (S1 `HandlerHello.handle`):
1. A different editor public key than the one already bound to this socket: `rejected`.
2. `sessionId` unknown or already completed: `invalid`.
3. Public key not in the keystore for this sender: `untrusted`. The plugin asks the sender in game to trust it (`EDITOR_SOCKET_UNTRUSTED` message, line 97) and keeps the attempt in memory. The editor then shows a trust prompt (S2 `components/Editor/Modals/TrustPrompt.vue`) and, once the user trusts, the plugin sends `trusted` through `trustConnection` (S1 `WebEditorSocket.java` lines 143-170, stores key via `keystore().trust`).
4. Otherwise: `accepted`.

Change request flow, live (S1 `HandlerChangeRequest.handle`, lines 47-100; S2 `worker.js` lines 194-240):
1. Editor POSTs its changes to bytebin and gets `key`.
2. Editor sends `{type:"change-request", code:key}` and waits 2 s for `change-response` `accepted`, then up to 10 s for `applied`.
3. Plugin sends `accepted`, downloads the document, applies it with `WebEditorResponse.apply` (session = the live session), then creates a follow-up session (new bytebin upload of the current state, `createFollowUpSession`, `WebEditorSession.java` lines 145-169) and sends `applied` with `newSessionCode`.
4. Editor loads `newSessionCode` (S2 `store/index.js` line 59, `dispatch('getEditorData', newSessionId)`).
5. If the socket is missing or fails, the editor shows the bytebin key in a "saved changes" modal for manual `applyedits` (S2 `store/index.js` `saveData`, lines 843-880, and `SavedChanges.vue`).

### 4.4 Keepalive and lifetime (S1 `WebEditorSocket.java` lines 171-224; S2 `worker.js` lines 99-121, 260-290)
- The plugin closes the channel if the editor never connects within 1 minute of the upload (`afterOpenFor1Minute`, line 175).
- After connect the plugin pings-checks every 10 s and closes if no ping for 1 minute (`keepalive`, line 194).
- The editor considers the plugin gone if no `pong` for more than 11 s and closes the socket (`worker.js` lines 105-109).
- The plugin answers `ping` with `pong {ok:true}`. If the plugin closes it sends `ok:false` (S2 `worker.js` lines 85-89).

---

## 5. What makes the editor "live" versus one-shot

- Live: the upload includes `socket: {protocolVersion, channelId, publicKey}` (section 2.7). The editor then opens the bytesocks channel, performs `hello` and signs everything. Saves go through `change-request`.
- One-shot: the upload has no `socket` key. The editor then does not open any WebSocket (S2 `store/index.js` `getEditorData`, lines around 571-604: `if (data.socket?.channelId) { socketConnect(...) }`). Saves produce a bytebin key shown to the user (S2 `saveData`, lines 849-880 `else` branch), and the admin runs `/lp applyedits <key>` on the server.

Current plugin behaviour: `createSocket()` is attempted first, and if it fails the session still works one-shot (`WebEditorSession.java` lines 90-105, errors 502/503 ignored). `createInitialSession` only adds `socket` when `this.socket != null` (line 126).

---

## 6. Is the simplest flow enough? Signature requirement

Simplest viable flow for another plugin (no socket, no signatures):

1. Build the JSON payload of section 2 with `metadata`, `permissionHolders`, `tracks`, `knownPermissions`, `potentialContexts`. Omit `socket`.
2. gzip the body. `POST <bytebin>/post` with `Content-Type: application/json; charset=utf-8`, `Content-Encoding: gzip`, `User-Agent: <your agent>`.
3. Read the key from `Location` (or from `{"key": ...}` in the body, see S3 README).
4. Show `https://luckperms.net/editor/<key>` to the admin (or your own editor URL pattern, section 8).
5. The admin edits and presses save. The editor shows a bytebin key.
6. The admin (or your plugin) reads that key with `GET <bytebin>/<key>`, checks that `sessionId` matches an upload you made and has not been applied, applies `changes` / deletions per section 3, then marks the session as done.

Signatures: no signature or key scheme is required for this flow, because the socket is the only place that checks signatures (S1 `WebEditorSocketListener.handleMessageFrame`). The bytebin upload and the response document are plain JSON with no signature.

Signatures become mandatory only if you use the hosted live socket. Then every frame needs a non-empty `signature`, and the editor verifies the plugin's frames with the `socket.publicKey` from the upload. The plugin verifies the editor's frames with the key from the `hello` message after the user trusts it.

---

## 7. Privacy and data retention

What leaves the server in one upload (section 2):
- Uploader name (`sender.getNameWithLocation()`, which can include a player name and location) and UUID (S1 `WebEditorRequest.formMetadata`, lines 173-176).
- Every selected group and user: `id`, `displayName`, and all normal-data nodes (permissions, parents, prefixes, meta, expiries, contexts). Up to 500 offline users when the `all` or `users` type is used (`MAX_USERS`, line 75).
- Server platform and plugin version, timestamp.
- The full permission list (`knownPermissions`) and the potential contexts.
- If live: the plugin public key and bytesocks channel id (no secret key leaves the server).

The bytebin document is readable by anyone with its code. There is no auth on `GET <bytebin>/<key>` (S3 `README.md`, "Read" section). The code is the only secret. Its length is set by bytebin config (`bytebin.misc.keylength`); the default is UNVERIFIED in this report.

Retention:
- bytebin lifetime is per upload with default plus per user agent overrides: `ExpiryHandler.getExpiry(userAgent, origin, host)` (S3 `util/ExpiryHandler.java`), where `0` or negative means never expire (S3 `ExpiryHandler.toDuration`, `minutes > 0 ? ... : Duration.ZERO`). The config keys are `bytebin.content.expiry` (minutes) and `bytebin.content.expiry.useragents` (S3 `util/Configuration.java` lines 175-176).
- The production values for `usercontent.luckperms.net` (default lifetime, whether `luckperms/editor` or `luckperms/...` has a special lifetime) are UNVERIFIED. The server config is not in the repositories read.
- The plugin's in-memory session map is cleared on restart (section 3.5).
- The editor stores its keypair in the browser `localStorage` (S2 `ws.js` `CryptoHelper`), and the plugin stores trusted editor keys in `editor-keystore.json` on the server (S1 `WebEditorKeystore.java`).
- The editor config also names `https://metadata.luckperms.net/` (`apiUrl`, S2 `config.json`). The store reads a `version` from an app-data call (S2 `store/index.js` around lines 523-524); the exact request and what it sends are UNVERIFIED.

Recommendation for your own implementation: send the minimum the editor needs (no uploader name or UUID if not needed, no offline users unless required, short expiry on the bytebin upload), and do not rely on bytebin codes as secrets for anything sensitive.

---

## 8. Implementation checklist for "use the same editor data, but own editor"

Option A (keep the hosted editor, one-shot): section 6 flow. Needs only bytebin access and the `/lp applyedits`-equivalent for applying. Remember `sessionId` must equal the upload key.

Option B (own editor with identical features): reproduce the payload (section 2) and response (section 3) formats exactly, and implement the same apply rules (section 3.5). The editor UI itself is in S2 (MIT); the protocol is not copyright, but copied code must keep the MIT notice.

Option C (live socket with the hosted editor): needs ECDSA P-256 keypair, SPKI base64 public key in the upload, bytesocks `create`, WebSocket to channel, signing of every frame, trust handling (section 4). Plenty of room for mistakes; only worth it for live editing.

---

## 9. License

- LuckPerms plugin (S1): MIT. Source headers state "This file is part of LuckPerms, licensed under the MIT License."
- LuckPermsWeb editor (S2): MIT (`LICENSE.txt` in the repository root reads "The MIT License"). Also reported as MIT by the repository metadata search.
- bytebin (S3) and bytesocks (S4): MIT (GitHub API `license.spdx_id: MIT`).
- Protocol facts are not copyrightable, but copying the Java or JS code requires keeping the MIT notice.

---

## 10. UNVERIFIED items (what could not be confirmed)

1. The user wiki page https://luckperms.net/wiki/Web-Editor could not be read (the fetch returned only the title). The raw Markdown in https://github.com/LuckPerms/wiki (`Web-Editor.md`) returned 404. Nothing from the wiki is used in this report.
2. (Resolved) Holder `type` strings are `"user"` and `"group"` (section 2.3).
3. (Partly resolved) Node `type` strings are verified (section 2.5). The key formats for prefix, suffix, meta, weight and display name nodes were not read from the upstream builders.
4. Default bytebin lifetime and key length for `usercontent.luckperms.net` (section 7).
5. Whether the production bytebin enforces the per-user-agent lifetime for `luckperms/editor`.
6. The exact trust prompt flow in game (`EDITOR_SOCKET_UNTRUSTED` message and `TrustEditorCommand.java`) was not read in full.
7. Whether the editor's apply flow works for groups created in the editor when the plugin already has a group with the same name (the plugin creates or loads by name, so it should work, but this was not tested).
8. No end-to-end run was performed. The description of behaviour is from reading source, not from running the editor against a server.

---

## 11. Blocking items for an implementation

None of the UNVERIFIED items blocks the one-shot flow (sections 2, 3, 6), provided the implementation accepts the reconstructed example values and checks the exact node `type` strings against the target LuckPerms API. The items that matter for production are item 4 (retention of bytebin pastes on the public host) and item 1 (the wiki was not read, so any user-facing behaviour described only there is missing).

---

## 12. Implementation in Soulshale Perms

`/perms editor [builtin|luckperms]` and `/perms applyedits <code> [--force]` implement the one-shot flow of section 6 (no socket, no signatures). The code is in `src/luckperms/`: `payload.rs` (documents), `http.rs` (HTTPS client behind a trait), `apply.rs` (applying through the permission service), `mod.rs` (sessions).

- Config section `[editor]`: `default`, `luckperms`, `luckperms_editor_url`, `luckperms_bytebin_url`. With `luckperms = false` the choice answers that it is disabled. Only `https://` bytebin URLs are accepted.
- Privacy: the command says before uploading how many groups, tracks and online players go to which host. Offline users are never uploaded. The uploader name and UUID are part of the document (section 7), as LuckPerms itself sends them.
- Our contexts are `server`, `world` and `gamemode`. A saved node with any other context key, or several values for one key, is skipped and reported as a warning; it is never applied without its context.
- Expiry: epoch seconds on the wire, milliseconds inside. Upload rounds down, so a node never lives longer than it does here.
- Sessions: kept in memory, 24 hours, at most 20. A code is claimed and marked done in one step before applying. `--force` skips the session checks but a document without `sessionId` is always refused.
- The default group is never deleted. Users that are neither online nor stored are skipped with a warning. Groups our service cannot name (LuckPerms allows more characters) are reported, not created.
- HTTP: `ureq` 3 with `rustls` (ring provider, bundled web roots) and `flate2` for the gzip of the upload. 10 second timeout, 1 MiB download limit, no redirects.
