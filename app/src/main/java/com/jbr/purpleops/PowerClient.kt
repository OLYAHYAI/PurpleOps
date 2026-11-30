package com.jbr.purpleops

import android.content.Context
import org.json.JSONObject

/**
 * Extinction pilotée : le téléphone DEMANDE, wol-pi ORCHESTRE (compte `power`,
 * commande imposée `power-request`, scripts dans `power/` du dépôt).
 *
 * La séquence tourne sur le Pi (unité systemd) : si l'appli est tuée ou si le
 * réseau mobile coupe, elle continue ; l'appli la reprend par [last] / [job].
 * Aucun secret Proxmox ni PBS sur le téléphone : seul le Pi a une clé vers les
 * machines, et chacune n'accepte de lui qu'une commande imposée.
 */
object PowerClient {

    const val USER = "power"
    const val P_JOB = "power_job"          // dernier job suivi (reprise après redémarrage de l'appli)
    val TARGETS = setOf("f4blox", "pve", "proxmox", "pbs", "pc")
    private val TERMINAL = setOf("done", "failed", "cancelled")

    data class Job(
        val id: String, val target: String, val state: String, val step: String,
        /** machine -> texte d'avancement (ordre d'insertion du Pi). */
        val nodes: Map<String, String>,
        /** Invités qui résistent : nœud + ids, quand state == "blocked". */
        val blockedNode: String?, val blockedIds: String?,
    ) {
        val terminal get() = state in TERMINAL
    }

    private fun prefs(ctx: Context) = ctx.getSharedPreferences("purpleops", Context.MODE_PRIVATE)
    fun savedJob(ctx: Context): String? = prefs(ctx).getString(P_JOB, null)
    private fun saveJob(ctx: Context, id: String?) {
        val e = prefs(ctx).edit()
        if (id == null) e.remove(P_JOB) else e.putString(P_JOB, id)
        e.apply()
    }

    private val ID = Regex("""^\d{8}-\d{6}-[0-9a-f]{4}$""")

    /** Lance l'extinction d'une machine, ou de tout (`all`). Renvoie l'id du job. */
    suspend fun start(ctx: Context, target: String): Result<String> {
        require(target in TARGETS || target == "all") { "cible hors liste" }
        val cmd = if (target == "all") "off-all" else "off $target"
        return runCatching {
            val out = WolClient.exec(ctx, USER, cmd)
            if (out.startsWith("error=busy")) throw IllegalStateException("une extinction est déjà en cours (${out.substringAfter("job=")})")
            val id: String = Regex("""job=(\S+)""").find(out)?.groupValues?.get(1)
                ?: throw IllegalStateException("réponse inattendue « ${out.take(60)} »")
            if (!ID.matches(id)) throw IllegalStateException("identifiant de job invalide")
            id
        }.also { r ->
            audit(target, r.fold({ "started" }, { if (it.message.orEmpty().contains("déjà")) "busy" else "ssh_error" }))
            r.getOrNull()?.let { saveJob(ctx, it) }
        }
    }

    /**
     * État des machines VU PAR LE PI (LAN, ou Tailscale pour le PC) : source plus fiable
     * que la sonde du téléphone, qui dépend de Tailscale sur chaque nœud (pve hors ligne
     * dans Tailscale le 30/11 alors qu'il tournait). « pc » absent si non configuré.
     */
    suspend fun status(ctx: Context): Map<String, Boolean> {
        val out = WolClient.exec(ctx, USER, "status")
        if (!out.startsWith("{")) return emptyMap()
        val j = JSONObject(out)
        return j.keys().asSequence().associateWith { j.optBoolean(it) }
    }

    suspend fun job(ctx: Context, id: String): Job? = parse(WolClient.exec(ctx, USER, "job $id"))
    suspend fun last(ctx: Context): Job? = parse(WolClient.exec(ctx, USER, "last"))

    /** Réponse à un job bloqué : force | wait | abort. */
    suspend fun decide(ctx: Context, id: String, d: String): Result<Unit> = runCatching {
        require(d in setOf("force", "wait", "abort"))
        val out = WolClient.exec(ctx, USER, if (d == "abort") "cancel $id" else "decide $id $d")
        check(out.startsWith("ok=")) { "refus du Pi : ${out.take(60)}" }
        audit("decide-$d", "sent")
    }

    /** Éteint wol-pi lui-même (refusé par le Pi si un job tourne). */
    suspend fun piOff(ctx: Context): Result<String> = runCatching {
        val out = WolClient.exec(ctx, USER, "pi-off")
        check(out.startsWith("result=shutdown")) {
            if (out.startsWith("error=busy")) "une extinction est en cours : attendre sa fin" else "refus du Pi : ${out.take(60)}"
        }
        "shutdown"
    }.also { audit("wol-pi", it.fold({ "shutdown" }, { "ssh_error" })) }

    fun forget(ctx: Context) = saveJob(ctx, null)

    private fun parse(out: String): Job? {
        if (!out.startsWith("{")) return null
        val j = JSONObject(out)
        val nodes = LinkedHashMap<String, String>()
        j.optJSONObject("nodes")?.let { n -> n.keys().forEach { k -> nodes[k] = n.optString(k) } }
        val b = if (j.isNull("blocked")) null else j.optJSONObject("blocked")
        return Job(j.optString("id"), j.optString("target"), j.optString("state"), j.optString("step"),
            nodes, b?.optString("node"), b?.optString("ids"))
    }

    /** Trace côté téléphone (agent 027) → règles 100317 / 100318. */
    private val sysFmt = java.text.SimpleDateFormat("MMM dd HH:mm:ss", java.util.Locale.US)
    private suspend fun audit(target: String, result: String) {
        RootRunner.logRun("${sysFmt.format(java.util.Date())} localhost purpleops: cmd=poweroff $target result=$result")
    }
}
