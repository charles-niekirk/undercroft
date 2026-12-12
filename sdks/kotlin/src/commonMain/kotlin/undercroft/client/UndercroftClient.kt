package undercroft.client

import io.ktor.client.HttpClient
import io.ktor.client.HttpClientConfig
import io.ktor.client.engine.HttpClientEngine
import io.ktor.client.plugins.contentnegotiation.ContentNegotiation
import io.ktor.serialization.kotlinx.json.json
import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.json.Json
import undercroft.client.api.OpsApi
import undercroft.client.api.ReportsApi
import undercroft.client.infrastructure.HttpResponse

/**
 * A client for one Undercroft API and, optionally, one API key.
 *
 * ```kotlin
 * val undercroft = UndercroftClient("https://api.example.com", apiKey = "uc_live_…")
 * val report = undercroft.reports.report("ZZ1 1ZZ", uprn = "900000000001").bodyOrThrow()
 * ```
 *
 * [reports] and [ops] are the generated APIs. Their calls return a generated
 * `HttpResponse`: read it with the [bodyOrThrow] extension, which throws [UndercroftException] for a
 * problem response. Do not call `reports.reportStream`; it reads the whole stream as a
 * string. Use [streamReport] instead.
 *
 * The API key is sent as `Authorization: Bearer <key>` on every request, and is not logged.
 * Keep it on a server or in secure storage, never in a published app's resources.
 *
 * @param apiKey `uc_live_<public id>_<secret>`, from `undercroft keys create`. Leave it out
 *   only against a local server run with `UNDERCROFT_REQUIRE_API_KEY=false`.
 * @param engine A Ktor engine to use instead of the platform default (tests, proxies). The
 *   caller owns it: [close] does not close it.
 * @param configure Extra Ktor client configuration, e.g. timeouts or logging. Do not log
 *   request headers: they hold the key.
 */
class UndercroftClient(
    private val baseUrl: String,
    private val apiKey: String? = null,
    engine: HttpClientEngine? = null,
    configure: HttpClientConfig<*>.() -> Unit = {},
) {
    private val http: HttpClient = run {
        val config: HttpClientConfig<*>.() -> Unit = {
            install(ContentNegotiation) { json(clientJson) }
            configure()
        }
        if (engine != null) HttpClient(engine, config) else HttpClient(config)
    }

    /** Reports, saved reports, addresses and sources. */
    val reports: ReportsApi = ReportsApi(baseUrl, http).also { api -> apiKey?.let(api::setBearerToken) }

    /** The liveness and readiness probes. They need no key. */
    val ops: OpsApi = OpsApi(baseUrl, http)

    /**
     * Streams a report from `GET /v1/report/stream`: a [ReportStreamEvent.Card] as each
     * source finishes, then one [ReportStreamEvent.Summary].
     *
     * Cards replace by `id`: keep the last one for each. The flow throws
     * [UndercroftException] for a refusal before the stream starts (bad postcode, 401, 429)
     * or for an `error` event, and [IncompleteStreamException] when the stream ends without
     * a summary. A dropped connection fails the flow with the engine's own exception. In
     * every case the report failed: discard its cards and ask again. Cancelling the
     * collector cancels the request, and the server stops the report's work.
     *
     * @param uprn The property's UPRN, as a string.
     */
    fun streamReport(postcode: String, uprn: String? = null): Flow<ReportStreamEvent> =
        streamReport(http, clientJson, baseUrl, apiKey, postcode, uprn)

    /**
     * Releases the HTTP client this object made. A caller-supplied [engine] is not closed
     * with it: the caller owns it, and closes it when done.
     */
    fun close() = http.close()
}

/** How every response is decoded. A newer API may add fields, so unknown keys are ignored. */
internal val clientJson = Json { ignoreUnknownKeys = true }

/** Reads a generated response's body, or throws [UndercroftException] for a non-2xx. */
suspend fun <T : Any> HttpResponse<T>.bodyOrThrow(): T {
    if (success) return body()
    throw UndercroftException.from(response, clientJson)
}
