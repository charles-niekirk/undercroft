package undercroft.client

/** Made-up data only: `ZZ1 1ZZ` is not a real postcode and 9-prefixed UPRNs are not real. */
object Fixtures {
    const val KEY = "uc_live_000000000000_test"
    const val POSTCODE = "ZZ1 1ZZ"
    const val UPRN = "900000000001"

    fun card(id: String = "environment.noise", severity: String = "AMBER", extra: String = "") =
        """{"id":"$id","category":"ENVIRONMENT","severity":"$severity","title":"A card",""" +
            """"summary":"Made-up finding.","caveats":[],"details":{"db":66.0,"months":[1,2]},""" +
            """"provenance":{"source_id":"DEFRA_NOISE","source_dataset":"Made-up dataset",""" +
            """"source_url":"https://example.invalid/","licence":"OGL-UK-3.0","cached":false,"stale":false}$extra}"""

    fun summary(ids: List<String> = listOf("environment.noise")) =
        """{"query":{"postcode":"$POSTCODE","uprn":"$UPRN"},"generated_at":"2026-12-11T09:30:01Z",""" +
            """"precision":"BUILDING_UPRN","coordinates":{"wgs84":{"latitude":51.5,"longitude":-1.5}},""" +
            """"jurisdiction":{"country":"ENGLAND","unsupported_sources":["NRW_FLOOD"]},""" +
            """"summary":{"red":0,"amber":1,"info":0,"clear":0,"unavailable":0},""" +
            """"attributions":[],"card_ids":[${ids.joinToString(",") { "\"$it\"" }}]}"""

    fun event(name: String, data: String) = "event: $name\ndata: $data\n\n"

    fun problem(status: Int, slug: String) =
        """{"type":"urn:undercroft:problem:$slug","title":"$slug","status":$status}"""
}
