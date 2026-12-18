# Undercroft Kotlin Multiplatform client

A Kotlin client for the [Undercroft API](../../docs/API.md): UK property reports as Catch
Cards. It is a Kotlin Multiplatform library on [Ktor](https://ktor.io/) and
`kotlinx.serialization`. It builds for the JVM, which includes Android, and for iOS
(`iosArm64` and `iosSimulatorArm64`).

The API and models are generated from [`openapi.json`](../../openapi.json) with
[OpenAPI Generator](https://openapi-generator.tech/) (the `kotlin` generator, `multiplatform`
library). The only hand-written parts are in
[`src/commonMain`](src/commonMain/kotlin/undercroft/client): [`UndercroftClient`](src/commonMain/kotlin/undercroft/client/UndercroftClient.kt)
(API-key handling), the errors, and the report stream.

The generated sources are not committed. Gradle's `generateClient` task writes them to
`build/generated/openapi` before every compile, so they cannot lag behind `openapi.json`,
and CI's drift check on that file covers this SDK too. Generator and library versions are
pinned in [`gradle/libs.versions.toml`](gradle/libs.versions.toml). One generator template is
overridden ([`templates/enum_class.mustache`](templates/enum_class.mustache)), for the enum
behaviour described below.

## Build and test

You need JDK 17 or later. The Gradle wrapper does the rest. The iOS targets need a Mac
with Xcode 27 (Kotlin 2.5.0 is tested with it): on Linux and Windows Gradle skips them and
builds the JVM target alone.

The iOS simulator tests run in CI nightly and on pushes to `main`, not on pull requests,
because GitHub's macOS arm64 runners are capacity-constrained. A pull request that touches
this directory must list a local `./gradlew iosSimulatorArm64Test` run in its test plan.

```bash
cd sdks/kotlin
./gradlew build                 # generates the client, compiles, runs the tests
./gradlew jvmTest
./gradlew iosSimulatorArm64Test # the same commonTest suite, on the iOS simulator (Mac only)
```

## Use

```kotlin
import undercroft.client.*

val undercroft = UndercroftClient(
    baseUrl = "https://api.example.com",
    apiKey = System.getenv("UNDERCROFT_API_KEY"), // uc_live_…, from `undercroft keys create`
)

// A UPRN is a String everywhere: never a Long.
val report = try {
    undercroft.reports.report(postcode = "ZZ1 1ZZ", uprn = "900000000001").bodyOrThrow()
} catch (e: UndercroftException) {
    // e.slug is e.g. "rate-limited"; e.retryAfterSeconds says how long to wait.
    throw e
}

for (card in report.cards) println("${card.severity} ${card.id} ${card.title}")
```

`undercroft.reports` has `report`, `save`, `fetch`, `addresses` and `sources`, and
`undercroft.ops` has the probes. They return the generator's `HttpResponse<T>`; read it with
the `bodyOrThrow()` extension, which throws `UndercroftException` for a problem response.
Calls are `suspend` functions.

### Authentication

Pass the key to `UndercroftClient`. It is sent as `Authorization: Bearer <key>` on every
request and is not logged or stored anywhere else. Keep it on a server or in secure
storage. A key compiled into a published app's resources is public, so a mobile app
should call its own backend, which holds the key. If you add Ktor's `Logging` plugin
through `configure`, do not log headers.

Leave `apiKey` out only against a local server run with `UNDERCROFT_REQUIRE_API_KEY=false`.

### Streaming a report

`GET /v1/report/stream` sends each card as soon as its source answers, as
[Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html).
OpenAPI cannot describe that, so `streamReport` is hand-written, on Ktor.
**Do not call the generated `reports.reportStream`**: it reads the whole body as one string.

```kotlin
val cards = linkedMapOf<String, CatchCard>()

try {
    undercroft.streamReport(postcode = "ZZ1 1ZZ").collect { event ->
        when (event) {
            is ReportStreamEvent.Card -> cards[event.card.id] = event.card // replace by id
            is ReportStreamEvent.Summary -> {
                // The report minus its cards; always last.
                val ordered = event.summary.cardIds.mapNotNull(cards::get)
            }
        }
    }
} catch (e: IncompleteStreamException) {
    // the stream ended without a summary
}
```

The event payloads are the generated `CatchCard` and `ReportSummary` models. Cancelling the
collecting coroutine (or stopping with `first()` or `take()`) cancels the request, and the
server then stops the report's work.

**A stream that ends without a `summary` is a failed report.** The flow throws
`IncompleteStreamException` then, and `UndercroftException` for an `error` event or a refusal
before the stream starts (a bad postcode, 401, 429). `UnexpectedResponseException` means a 2xx
that was not `text/event-stream` (a proxy's page, say), and `SseLimitException` a line or event
over 1 MiB. A dropped connection fails the flow with the engine's own exception. In every case discard the cards you have and ask again: a partial
set of cards is not a report, and a missing card is not a clear one.

### Errors

Problem responses are RFC 9457 `application/problem+json`. `UndercroftException` carries
`status`, `problem`, `slug` and `retryAfterSeconds`. Honour `retryAfterSeconds` on 429
`rate-limited` and 503 `overloaded`. On 503 `report-expiring` from `save`, retry after it and
the report is built with fresh data. On 429 `saved-report-limit` from `save`, the key holds as many
unexpired saved reports as it may; `retryAfterSeconds` says when enough have expired.

A saved report (`reports.fetch`) that is past its `expires_at` answers 404
`saved-report-not-found`, the same as an id that never existed. Save a new one to keep it longer.

### Closing

`close()` releases the HTTP client the object made. An `engine` you pass in is yours: it is not
closed, so close it yourself when you are done with it.

### Types worth knowing

- **UPRNs are `String`**, in requests and responses (the spec's `Uprn` is a string schema).
- **Enums tolerate values added later.** Every generated enum (`Severity`,
  `UnavailableReason`, `Category`, …) has an extra `UNRECOGNISED` entry, and any value the
  client does not know decodes to it instead of failing the whole report. The generator's own
  `enumUnknownDefaultCase` option does not cover the multiplatform library, hence the
  template override. Make your `when` over a `Severity` exhaustive, and treat `UNRECOGNISED`
  like `INFO` at best, never as `CLEAR`. It is not sent back to the API: do not put it in a
  request.
- Unknown JSON fields are ignored.
- `details` and `geometry` on a card are `Map<String, JsonElement>?`.
- Timestamps are `kotlinx.datetime.Instant` and dates `LocalDate`. `Instant` is a deprecated
  typealias of `kotlin.time.Instant` in kotlinx-datetime 0.8, which makes the compiler warn in
  the generated models. The generator has no option for `kotlin.time` yet.

## Targets

| Target | Ktor engine | Notes |
| --- | --- | --- |
| `jvm()` | OkHttp | JDK 17+. Also what an Android app uses, see below. |
| `iosArm64()` | Darwin | Devices. |
| `iosSimulatorArm64()` | Darwin | Simulators on Apple-silicon Macs. |

There is no `iosX64`: Kotlin 2.5 no longer supports Intel Mac hosts. The generated code and
the hand-written helpers live in `commonMain` and use nothing platform-specific; the engines
are the only per-platform dependency (`jvmMain`, `iosMain`).

**Android.** There is no Android-library target. An Android Kotlin Multiplatform library
(`com.android.kotlin.multiplatform.library`) resolves the `jvm()` variant, including when
this build is included as a composite build
(`includeBuild("path/to/sdks/kotlin")`, then `api("undercroft:undercroft-client")`). The SDK
then brings Ktor's OkHttp engine, and OkHttp 5.5 needs the consumer's `compileSdk` to be 37
or later.

## Versioning

The SDK is built from the `openapi.json` at the same commit, so it describes that version of
the API. Not published to a Maven repository yet.
