package local.asb.companion.ui

/** A trailing context suffix on a model ID, for example `[1m]`; shown upper case as its own part. */
private val modelSuffix = Regex("""^(.*?)\[([^\]]+)]$""")

/** A Claude model ID, for example `claude-opus-5-5` -> `Opus 5.5`. */
/** A dated release, for example `claude-sonnet-4-5-20250929`, names the same model without its date. */
private val claudeModel = Regex("""^claude-([a-z]+)-(\d+)-(\d{1,2})(?:-\d{8})?$""")

/** The name of a model ID: `<Family> <major>.<minor>` for a Claude ID, else the ID as given, cut to 24 code points with `…`. */
internal fun modelName(id: String): String {
    claudeModel.matchEntire(id)?.let { match ->
        val (family, major, minor) = match.destructured
        return family.replaceFirstChar { it.uppercaseChar() } + " " + major + "." + minor
    }
    return if (id.codePointCount(0, id.length) <= 24) id else takeCodePoints(id, 23) + "…"
}

/** The parts of a row's model and effort: the name, the upper-case suffix, and the effort; "" when absent. */
private data class ModelParts(val name: String, val suffix: String, val effort: String)

private fun modelParts(model: String, effort: String): ModelParts {
    val match = modelSuffix.matchEntire(model)
    val id = match?.groupValues?.get(1) ?: model
    return ModelParts(modelName(id), match?.groupValues?.get(2)?.uppercase().orEmpty(), effort)
}

/** The label `<model name> · <SUFFIX> · <effort>`, one or two of them, or "" (view only). */
internal fun modelLabel(model: String, effort: String): String {
    val parts = modelParts(model, effort)
    return listOf(parts.name, parts.suffix, parts.effort).filter { it.isNotEmpty() }.joinToString(" · ")
}

/** The TalkBack words of the label: `Model <name> <SUFFIX>, effort <effort>`, only the parts that are present. */
internal fun modelSpoken(model: String, effort: String): String {
    val parts = modelParts(model, effort)
    val name = listOf(parts.name, parts.suffix).filter { it.isNotEmpty() }.joinToString(" ")
    return listOfNotNull(
        name.takeIf { it.isNotEmpty() }?.let { "Model $it" },
        parts.effort.takeIf { it.isNotEmpty() }?.let { "effort $it" },
    ).joinToString(", ")
}
