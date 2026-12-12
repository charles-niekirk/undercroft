package undercroft.client

import io.ktor.client.statement.HttpResponse
import io.ktor.client.statement.bodyAsText
import io.ktor.http.HttpHeaders
import kotlinx.serialization.json.Json
import undercroft.client.model.Problem

/**
 * The API refused a request with a problem response, or a report stream reported one.
 *
 * [problem]'s `type` is `urn:undercroft:problem:<slug>`; match on [slug], not the title.
 * For 429 `rate-limited` and 503 `overloaded` or `report-expiring`, [retryAfterSeconds]
 * says how long to wait.
 */
class UndercroftException(
    val status: Int,
    val problem: Problem? = null,
    val retryAfterSeconds: Long? = null,
) : RuntimeException(problem?.let { "${it.title} ($status)" } ?: "request failed ($status)") {
    /** The problem's slug, e.g. `rate-limited`, if the body was a problem object. */
    val slug: String? get() = problem?.type?.substringAfterLast(':')

    internal companion object {
        suspend fun from(response: HttpResponse, json: Json): UndercroftException {
            val problem = runCatching {
                json.decodeFromString(Problem.serializer(), response.bodyAsText())
            }.getOrNull()
            val retryAfter = response.headers[HttpHeaders.RetryAfter]?.trim()?.toLongOrNull()
            return UndercroftException(response.status.value, problem, retryAfter)
        }
    }
}

/**
 * A report stream ended without a `summary` event: the report failed.
 *
 * The cards received before it are not a complete report. Discard them and ask again.
 */
class IncompleteStreamException :
    RuntimeException("the report stream ended without a summary: the report failed")

/**
 * A 2xx answer to the stream request was not `text/event-stream`: a proxy's page, or
 * something else standing in front of the API.
 */
class UnexpectedResponseException(val contentType: String?) :
    RuntimeException("expected a text/event-stream response, got ${contentType ?: "no content type"}")
