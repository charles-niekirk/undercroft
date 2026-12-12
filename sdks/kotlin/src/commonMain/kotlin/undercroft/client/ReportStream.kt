package undercroft.client

import io.ktor.client.HttpClient
import io.ktor.client.request.accept
import io.ktor.client.request.header
import io.ktor.client.request.parameter
import io.ktor.client.request.prepareGet
import io.ktor.client.statement.bodyAsChannel
import io.ktor.http.ContentType
import io.ktor.http.HttpHeaders
import io.ktor.utils.io.readUTF8Line
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.serialization.json.Json
import undercroft.client.model.CatchCard
import undercroft.client.model.Problem
import undercroft.client.model.ReportSummary

/** An event from `GET /v1/report/stream`. */
sealed interface ReportStreamEvent {
    /** One Catch Card, sent as soon as its source finished. Cards replace by `id`. */
    data class Card(val card: CatchCard) : ReportStreamEvent

    /** Everything in the report but its cards. Always last: the report is complete. */
    data class Summary(val summary: ReportSummary) : ReportStreamEvent
}

internal fun streamReport(
    http: HttpClient,
    json: Json,
    baseUrl: String,
    apiKey: String?,
    postcode: String,
    uprn: String?,
): Flow<ReportStreamEvent> = flow {
    http.prepareGet("${baseUrl.trimEnd('/')}/v1/report/stream") {
        parameter("postcode", postcode)
        if (uprn != null) parameter("uprn", uprn)
        accept(ContentType.Text.EventStream)
        if (apiKey != null) header(HttpHeaders.Authorization, "Bearer $apiKey")
    }.execute { response ->
        if (response.status.value !in 200..299) throw UndercroftException.from(response, json)

        val channel = response.bodyAsChannel()
        val parser = SseParser()
        while (true) {
            val line = channel.readUTF8Line() ?: break
            val event = parser.line(line) ?: continue
            when (event.event) {
                "card" -> emit(ReportStreamEvent.Card(json.decodeFromString(CatchCard.serializer(), event.data)))
                "summary" -> {
                    emit(ReportStreamEvent.Summary(json.decodeFromString(ReportSummary.serializer(), event.data)))
                    return@execute
                }
                "error" -> {
                    val problem = json.decodeFromString(Problem.serializer(), event.data)
                    throw UndercroftException(problem.status, problem)
                }
                // An event this version does not know: skip it, so newer servers can add some.
                else -> Unit
            }
        }
        throw IncompleteStreamException()
    }
}
