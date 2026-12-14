# RCS source provenance

The type 130 protocol and bridge behavior were read from DiPlay at
`bf1238ee49dde1f23dd0b8ced1f46893107095f8` and xcertplay at
`1298fb35e29ee30e7bd849cb0e751b52aa22a13f`, specifically:

- `shared/src/main/java/com/shilapi/xcertplay/airplay/CarPlayMediaEngine.kt`
- `shared/src/main/java/com/shilapi/xcertplay/airplay/IapTunnel.kt`
- `shared/src/main/java/com/shilapi/xcertplay/airplay/AirPlayIapTunnelStream.kt`
- `shared/src/main/java/com/shilapi/xcertplay/iap2/wire/Iap2CsmFramer.kt`
- `shared/src/test/java/com/shilapi/xcertplay/iap2/Iap2ProtocolTest.kt`
- `shared/src/test/java/com/shilapi/xcertplay/airplay/CarPlayMediaEngineTest.kt`

The MainAudio microphone policy also follows DiPlay's
`CarPlayMediaEngine.wantsMicrophone` and `microphoneConfig`, checked against
`shared/src/test/java/com/shilapi/xcertplay/airplay/AppMicrophoneRequestTest.kt`
at the same revision. The Rust descriptor retains missing input separately
from explicit Boolean/integer false and applies the reference role and valid
uplink-port requirements. The parent's real Siri trace released type102 before
type100 SETUP, so this phase retains CatPlay's existing audio slots; it does
not port the keyed storage from `CarPlayAudioStreamIsolationTest.kt`.

Both reference checkouts carry GNU GPL version 3. Their license text is preserved
in `LICENSE-GPL-3.0`. The `Carlife/carplay-rcs/src/` protocol implementation and shared CatPlay bridge is a Rust adaptation of
the referenced protocol behavior and is provided under GPL-3.0. The new client
CSM stream framing follows that reference framing and uses CatPlay's existing
header parser and registry; it is also provided under GPL-3.0. Attribution to
the DiPlay and xcertplay contributors is retained here; no Kotlin source file
has been copied into this overlay.

The integration patches are applied to CatPlay's real receiver and client APIs.
Original FILE session support remains present. There are no overlay manifests or
source-path wrappers. No software identity, certificate, private key or reference
pairing store is bundled.
