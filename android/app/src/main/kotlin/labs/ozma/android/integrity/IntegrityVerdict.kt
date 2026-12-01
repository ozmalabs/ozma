package labs.ozma.android.integrity

data class IntegrityVerdict(
    val provider: String,
    val token: String?,
    val error: String? = null,
)
