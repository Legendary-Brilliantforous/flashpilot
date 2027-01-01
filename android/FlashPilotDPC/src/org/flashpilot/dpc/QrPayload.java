package org.flashpilot.dpc;

import org.json.JSONObject;

/**
 * Parses and validates an Android device-owner provisioning QR payload
 * (the JSON blob produced for the setup wizard's QR provisioning flow).
 *
 * Pure helper around Android's built-in org.json; no external libraries.
 * Never throws on malformed input — returns a result with warnings instead.
 */
final class QrPayload {

    // Keys understood by Android's provisioning flow.
    static final String K_COMPONENT =
            "android.app.extra.PROVISIONING_DEVICE_ADMIN_COMPONENT_NAME";
    static final String K_DOWNLOAD_LOCATION =
            "android.app.extra.PROVISIONING_DEVICE_ADMIN_PACKAGE_DOWNLOAD_LOCATION";
    static final String K_PACKAGE_NAME =
            "android.app.extra.PROVISIONING_DEVICE_ADMIN_PACKAGE_NAME";
    static final String K_SIGNATURE_CHECKSUM =
            "android.app.extra.PROVISIONING_DEVICE_ADMIN_SIGNATURE_CHECKSUM";
    static final String K_ADMIN_EXTRAS =
            "android.app.extra.PROVISIONING_ADMIN_EXTRAS_BUNDLE";
    static final String K_SKIP_ENCRYPTION =
            "android.app.extra.PROVISIONING_SKIP_ENCRYPTION";
    static final String K_LEAVE_SYSTEM_APPS =
            "android.app.extra.PROVISIONING_LEAVE_ALL_SYSTEM_APPS_ENABLED";
    static final String K_USE_MOBILE_DATA =
            "android.app.extra.PROVISIONING_USE_MOBILE_DATA";
    static final String K_WIFI_SSID =
            "android.app.extra.PROVISIONING_WIFI_SSID";

    static final class Result {
        boolean valid;
        String raw;
        String componentName;
        String downloadLocation;
        String packageName;
        String signatureChecksum;
        String adminExtras;
        boolean skipEncryption;
        boolean leaveSystemAppsEnabled;
        boolean useMobileData;
        String wifiSsid;
        String dpcName;
        String summary;
        String warnings;

        boolean isValid() {
            return valid;
        }

        String describe() {
            StringBuilder sb = new StringBuilder();
            sb.append(summary != null ? summary : "No scan result yet.");
            if (warnings != null && !warnings.isEmpty()) {
                sb.append("\n\n").append(warnings);
            }
            return sb.toString();
        }
    }

    private QrPayload() {
    }

    /**
     * Parse raw scanned text. The setup-wizard QR format is a JSON object
     * whose keys are the PROVISIONING_* extras. Some generators wrap the
     * payload in a top-level "android.app.extra.PROVISIONING_..." style
     * object directly, so no wrapper is expected.
     */
    static Result parse(String raw) {
        Result r = new Result();
        r.raw = raw == null ? "" : raw;
        StringBuilder warn = new StringBuilder();
        StringBuilder sum = new StringBuilder();

        String text = r.raw.trim();
        if (text.isEmpty()) {
            r.valid = false;
            r.summary = "No QR data was returned.";
            r.warnings = "Empty scan result.";
            return r;
        }
        if (!text.startsWith("{")) {
            r.valid = false;
            r.summary = "Scanned content is not an Android provisioning QR payload.";
            r.warnings = "Expected a JSON object starting with '{'. "
                    + "Scanned text (first 120 chars): "
                    + (text.length() > 120 ? text.substring(0, 120) + "..." : text);
            return r;
        }

        JSONObject json;
        try {
            json = new JSONObject(text);
        } catch (Exception e) {
            r.valid = false;
            r.summary = "Scanned QR is not valid JSON, so it is not a provisioning payload.";
            r.warnings = "JSON parse error: " + e.getMessage();
            return r;
        }

        try {
            r.componentName = optString(json, K_COMPONENT);
            r.downloadLocation = optString(json, K_DOWNLOAD_LOCATION);
            r.packageName = optString(json, K_PACKAGE_NAME);
            r.signatureChecksum = optString(json, K_SIGNATURE_CHECKSUM);
            r.adminExtras = optString(json, K_ADMIN_EXTRAS);
            r.skipEncryption = json.optBoolean(K_SKIP_ENCRYPTION, false);
            r.leaveSystemAppsEnabled = json.optBoolean(K_LEAVE_SYSTEM_APPS, false);
            r.useMobileData = json.optBoolean(K_USE_MOBILE_DATA, false);
            r.wifiSsid = optString(json, K_WIFI_SSID);
        } catch (Exception e) {
            r.valid = false;
            r.summary = "Scanned QR JSON could not be read as provisioning fields.";
            r.warnings = "Field read error: " + e.getMessage();
            return r;
        }

        if (r.componentName == null || r.componentName.isEmpty()) {
            warn.append("- MISSING required device admin component name (")
                    .append(K_COMPONENT).append(").\n");
        } else if (!looksLikeComponent(r.componentName)) {
            warn.append("- INVALID device admin component name: '")
                    .append(r.componentName)
                    .append("'. Expected format 'package/.Receiver' or 'package/full.Class'.\n");
        }

        if (r.packageName == null || r.packageName.isEmpty()) {
            if (r.downloadLocation == null || r.downloadLocation.isEmpty()) {
                warn.append("- MISSING DPC package source: need either ")
                        .append(K_PACKAGE_NAME).append(" (preinstalled) or ")
                        .append(K_DOWNLOAD_LOCATION).append(" (download URL).\n");
            }
        }
        if (r.downloadLocation != null && !r.downloadLocation.isEmpty()
                && !looksLikeUrl(r.downloadLocation)) {
            warn.append("- INVALID download location (expected http/https URL): ")
                    .append(r.downloadLocation).append("\n");
        }

        if (r.signatureChecksum == null || r.signatureChecksum.isEmpty()) {
            warn.append("- WARNING: no signature checksum (")
                    .append(K_SIGNATURE_CHECKSUM)
                    .append("). Android requires it for downloaded DPCs; "
                            + "enrollment will fail signature verification.\n");
        } else if (!looksLikeBase64Url(r.signatureChecksum)) {
            warn.append("- INVALID signature checksum format (expected base64url "
                    + "SHA-256 of the signing cert): ")
                    .append(r.signatureChecksum).append("\n");
        }

        if (r.adminExtras != null && !r.adminExtras.isEmpty()) {
            try {
                // Must be a JSON object for Android to parse as a Bundle.
                new JSONObject(r.adminExtras);
            } catch (Exception e) {
                warn.append("- WARNING: admin extras bundle is not a JSON object: ")
                        .append(e.getMessage()).append("\n");
            }
        }

        r.dpcName = identifyDpc(r.componentName, r.packageName, r.downloadLocation);

        boolean hasComponent = r.componentName != null
                && looksLikeComponent(r.componentName);
        boolean hasSource = (r.packageName != null && !r.packageName.isEmpty())
                || (r.downloadLocation != null && looksLikeUrl(r.downloadLocation));
        r.valid = hasComponent && hasSource;

        // Build readable summary.
        sum.append("Provisioning QR payload parsed.\n");
        sum.append("DPC: ").append(r.dpcName).append("\n");
        if (r.componentName != null && !r.componentName.isEmpty()) {
            sum.append("Admin component: ").append(r.componentName).append("\n");
        }
        if (r.packageName != null && !r.packageName.isEmpty()) {
            sum.append("Package: ").append(r.packageName).append("\n");
        }
        if (r.downloadLocation != null && !r.downloadLocation.isEmpty()) {
            sum.append("Download: ").append(r.downloadLocation).append("\n");
        }
        if (r.signatureChecksum != null && !r.signatureChecksum.isEmpty()) {
            sum.append("Signature checksum: ").append(r.signatureChecksum).append("\n");
        }
        if (r.wifiSsid != null && !r.wifiSsid.isEmpty()) {
            sum.append("Wi-Fi SSID: ").append(r.wifiSsid).append("\n");
        }
        sum.append("Skip encryption: ").append(r.skipEncryption ? "yes" : "no").append("\n");
        sum.append("Keep system apps: ")
                .append(r.leaveSystemAppsEnabled ? "yes" : "no").append("\n");
        sum.append("Use mobile data: ")
                .append(r.useMobileData ? "yes" : "no").append("\n");
        if (r.adminExtras != null && !r.adminExtras.isEmpty()) {
            sum.append("Admin extras: ").append(r.adminExtras).append("\n");
        }
        sum.append(r.valid
                ? "Status: VALID provisioning payload."
                : "Status: INVALID or INCOMPLETE provisioning payload.");
        r.summary = sum.toString();
        r.warnings = warn.length() == 0 ? "" : "Warnings:\n" + warn.toString().trim();
        return r;
    }

    private static String optString(JSONObject o, String key) {
        if (!o.has(key) || o.isNull(key)) {
            return null;
        }
        Object v = o.opt(key);
        if (v instanceof String) {
            return ((String) v).trim();
        }
        return v == null ? null : String.valueOf(v);
    }

    private static boolean looksLikeComponent(String value) {
        int slash = value.indexOf('/');
        if (slash <= 0 || slash == value.length() - 1) {
            return false;
        }
        String pkg = value.substring(0, slash);
        String cls = value.substring(slash + 1);
        return pkg.indexOf('.') > 0 && !pkg.contains(" ")
                && (cls.startsWith(".") || cls.indexOf('.') > 0)
                && !cls.contains(" ");
    }

    private static boolean looksLikeUrl(String value) {
        return value.startsWith("http://") || value.startsWith("https://");
    }

    private static boolean looksLikeBase64Url(String value) {
        if (value.length() < 40) {
            return false;
        }
        for (int i = 0; i < value.length(); i++) {
            char c = value.charAt(i);
            boolean ok = (c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z')
                    || (c >= '0' && c <= '9') || c == '-' || c == '_' || c == '=';
            if (!ok) {
                return false;
            }
        }
        return true;
    }

    private static String identifyDpc(String component, String pkg, String url) {
        String combined = ((component == null ? "" : component) + " "
                + (pkg == null ? "" : pkg) + " " + (url == null ? "" : url))
                .toLowerCase();
        if (combined.contains("org.flashpilot.dpc")
                || combined.contains("flashpilot")) {
            return "FlashPilot DPC (org.flashpilot.dpc)";
        }
        if (combined.contains("com.afwsamples.testdpc")) {
            return "TestDPC (com.afwsamples.testdpc)";
        }
        if (combined.contains("com.google.android.apps.work.clouddpc")
                || combined.contains("com.google.android.apps.enterprise.dmagent")
                || combined.contains("android.devicepolicy")) {
            return "Android Device Policy (Google)";
        }
        String p = pkg;
        if ((p == null || p.isEmpty()) && component != null && component.contains("/")) {
            p = component.substring(0, component.indexOf('/'));
        }
        return p != null && !p.isEmpty()
                ? "Unknown / custom DPC (" + p + ")"
                : "Unknown / custom DPC";
    }
}
