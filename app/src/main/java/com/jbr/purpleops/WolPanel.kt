package com.jbr.purpleops

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.view.View
import android.widget.EditText
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

/**
 * Réglages › Réveil des nœuds (wol-pi).
 *
 * Appairage en deux temps, sans rien faire confiance implicitement :
 *  1. lecture de la clé d'hôte ed25519 du Pi, affichée avec son empreinte à
 *     comparer à `ssh-keygen -lf /etc/ssh/ssh_host_ecdsa_key.pub` (sur le Pi) ;
 *  2. génération de la clé du téléphone (Keystore) et affichage de la ligne
 *     `authorized_keys` à coller dans /home/wol/.ssh/authorized_keys.
 *
 * La ligne n'est utile qu'au moment de l'appairage : une fois appairé, elle est
 * repliée derrière « Afficher la ligne authorized_keys » (clé publique, pas un
 * secret, mais du bruit permanent dans les Réglages).
 */
class WolPanel(private val act: AppCompatActivity, root: View, private val ui: CoroutineScope) {

    private val status: TextView = root.findViewById(R.id.wolStatus)
    private val keyLine: TextView = root.findViewById(R.id.wolKeyLine)
    private val keyToggle: TextView = root.findViewById(R.id.wolKeyToggle)
    private val ctx: Context get() = act.applicationContext
    /** Ligne du compte `power` (extinction) : même clé, autre compte du Pi. */
    private val powerLine: TextView = root.findViewById(R.id.wolPowerLine)

    init {
        root.findViewById<View>(R.id.wolPair).setOnClickListener { pair() }
        root.findViewById<View>(R.id.wolTest).setOnClickListener { test() }
        root.findViewById<View>(R.id.wolForget).setOnClickListener { forget() }
        keyLine.setOnClickListener { copy(keyLine.text.toString().substringAfter("\n")) }
        powerLine.setOnClickListener { copy(powerLine.text.toString().substringAfter("\n")) }
        keyToggle.setOnClickListener { setKeyLineShown(keyLine.visibility != View.VISIBLE) }
        // Repli n8n : la clé n'est jamais réaffichée, seul son état l'est.
        val relayKey = root.findViewById<EditText>(R.id.cfgWolRelayKey)
        root.findViewById<View>(R.id.cfgWolRelaySave).setOnClickListener {
            val k = relayKey.text.toString().trim()
            if (k.isNotEmpty() && k.length < 32) { toast("Clé trop courte (32 caractères minimum)"); return@setOnClickListener }
            WakeRelay.setKey(ctx, k)
            relayKey.setText("")
            toast(if (k.isEmpty()) "Repli n8n désactivé" else "Clé du repli enregistrée (chiffrée)")
            refresh()
        }
        refresh()
    }

    private fun refresh() {
        status.text = if (WolClient.isPaired(ctx))
            "Appairé · wol-pi ${WolClient.host(ctx)} · clé du téléphone ${WolKey.fingerprint()}"
        else "Non appairé : APPAIRER, puis coller la ligne affichée sur le Pi."
        status.append(if (WakeRelay.isConfigured(ctx)) "\nRepli n8n : actif (si wol-pi est injoignable)" else "\nRepli n8n : désactivé")
        // Appairé : ligne repliée par défaut, dépliable à la demande.
        keyToggle.visibility = if (WolClient.isPaired(ctx)) View.VISIBLE else View.GONE
        if (!WolClient.isPaired(ctx)) setKeyLineShown(false)
    }

    private fun setKeyLineShown(shown: Boolean) {
        if (shown) {
            val ip = WolClient.phoneTailscaleIp() ?: "100.126.112.23"
            keyLine.text = "Réveil · /home/wol/.ssh/authorized_keys\n" + WolKey.authorizedKeysLine(ip)
            powerLine.text = "Extinction · /home/power/.ssh/authorized_keys\n" + WolKey.powerAuthorizedKeysLine(ip)
        }
        keyLine.visibility = if (shown) View.VISIBLE else View.GONE
        powerLine.visibility = keyLine.visibility
        keyToggle.text = if (shown) "Masquer les lignes authorized_keys" else "Afficher les lignes authorized_keys"
    }

    private fun pair() {
        status.text = "Lecture de la clé d'hôte de wol-pi…"
        ui.launch {
            val probe = try { WolClient.probeHostKey(ctx) } catch (e: Exception) {
                status.text = "Échec : ${e.message}"; return@launch
            }
            val (type, b64, fp) = probe
            if (type != WolClient.HOSTKEY_ALG) { status.text = "Clé d'hôte inattendue ($type) : refus."; return@launch }
            AlertDialog.Builder(act)
                .setTitle("Clé d'hôte de wol-pi")
                .setMessage("$type\n$fp\n\nCompare avec, sur le Pi :\nssh-keygen -lf /etc/ssh/ssh_host_ecdsa_key.pub\n\nNe fais confiance que si l'empreinte est identique.")
                .setPositiveButton("Faire confiance") { _, _ ->
                    WolClient.pin(ctx, b64)
                    refresh()
                    setKeyLineShown(true) // nécessaire juste après l'appairage
                    status.text = "Clé épinglée. Colle la 1re ligne dans /home/wol/.ssh/authorized_keys (réveil) et la 2de dans /home/power/.ssh/authorized_keys (extinction), sur le Pi, puis TESTER. Toucher une ligne = la copier."
                    copy(keyLine.text.toString().substringAfter("\n"))
                }
                .setNegativeButton("Refuser") { _, _ -> status.text = "Appairage annulé." }
                .show()
        }
    }

    private fun test() {
        if (!WolClient.isPaired(ctx)) { toast("Appaire d'abord"); return }
        AlertDialog.Builder(act).setTitle("Tester le réveil ?")
            .setMessage("Le test demande le réveil de F4BLOX (nœud SOC). S'il est allumé, wol-pi répond « déjà allumé » sans rien envoyer. La demande est auditée dans Wazuh.")
            .setPositiveButton("Tester") { _, _ ->
                status.text = "Test en cours…"
                ui.launch {
                    val r = WolClient.wake(ctx, "f4blox")
                    WolClient.audit("f4blox", r)
                    status.text = when (r) {
                        "already_up" -> "✓ OK : wol-pi a répondu « déjà allumé » pour F4BLOX (clé acceptée, clé d'hôte vérifiée)."
                        "sent" -> "✓ OK : paquet magique envoyé à F4BLOX (il était éteint)."
                        else -> "Résultat : $r"
                    }
                }
            }
            .setNegativeButton("Annuler", null).show()
    }

    private fun forget() {
        AlertDialog.Builder(act).setTitle("Oublier wol-pi ?")
            .setMessage("Supprime la clé du téléphone et la clé d'hôte épinglée. Pense à retirer les lignes « purpleops-wake » et « purpleops-power » sur le Pi.")
            .setPositiveButton("Oublier") { _, _ -> WolClient.unpair(ctx); refresh() }
            .setNegativeButton("Annuler", null).show()
    }

    private fun copy(s: String) {
        if (s.isBlank()) return
        (act.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).setPrimaryClip(ClipData.newPlainText("authorized_keys", s))
        toast("Ligne copiée")
    }

    private fun toast(s: String) = Toast.makeText(act, s, Toast.LENGTH_SHORT).show()
}
