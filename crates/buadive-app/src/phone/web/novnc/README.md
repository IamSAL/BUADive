# noVNC core

`core/` and `vendor/pako/` from [noVNC](https://github.com/novnc/noVNC) v1.7.0
(commit 63107bd06d9e1f6136ff21aeda8cd62cbf0d433e), unmodified. Licences: `LICENSE.txt`,
`docs/LICENSE.MPL-2.0` and `vendor/pako/LICENSE`.

`../live.js` and `../keys.js` also use these names that noVNC does not promise to keep. Check them
when updating: `RFB._sendMouse`, `RFB._rfbInitState`, `RFB._rfbConnectionState`,
`RFB._rfbCredentials`, `RFB._cursor` (`attach`, `detach`, `change`, `clear`, `move`) and
`Keyboard._allKeysUp`.
