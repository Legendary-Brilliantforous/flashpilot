package org.flashpilot.dpc;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.admin.DevicePolicyManager;
import android.content.Context;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/**
 * Launcher activity for the FlashPilot DPC. Shows device-owner status and
 * honest guidance, lets the user scan a device-owner provisioning QR for
 * validation (Android only accepts device-owner QR enrollment in the setup
 * wizard), and completes setup when already enrolled as device owner.
 * Built with framework widgets only — no resources, no support libs.
 * Works from API 26 (Android 8) through 34 (Android 14).
 */
public class MainActivity extends Activity {

    private static final int REQ_SCAN_QR = 1001;

    private TextView status;
    private TextView scanResult;
    private Button go;
    private Button scan;
    private Button unenroll;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        ScrollView scroll = new ScrollView(this);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setGravity(Gravity.CENTER_HORIZONTAL);
        int pad = (int) (16 * getResources().getDisplayMetrics().density);
        root.setPadding(pad, pad, pad, pad);

        status = new TextView(this);
        status.setTextSize(16);
        status.setPadding(0, 0, 0, pad);
        root.addView(status, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));

        go = new Button(this);
        go.setText("Complete setup (easy login)");
        go.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                String r = FpAdminReceiver.completeSetup(MainActivity.this);
                refresh("Last run: " + r);
            }
        });
        root.addView(go, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));

        scan = new Button(this);
        scan.setText("Scan provisioning QR");
        scan.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent i = new Intent(MainActivity.this, QrScanActivity.class);
                startActivityForResult(i, REQ_SCAN_QR);
            }
        });
        root.addView(scan, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));

        unenroll = new Button(this);
        unenroll.setText("Remove management enrollment");
        unenroll.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                confirmUnenroll();
            }
        });
        root.addView(unenroll, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));

        scanResult = new TextView(this);
        scanResult.setTextSize(14);
        scanResult.setTextColor(Color.DKGRAY);
        scanResult.setPadding(0, pad, 0, 0);
        scanResult.setTextIsSelectable(true);
        root.addView(scanResult, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT));

        scroll.addView(root);
        setContentView(scroll);

        // Device-owner auto-run (post-QR): enrollment is the authorization,
        // so complete setup once immediately when already device owner.
        boolean owner = isDeviceOwner();
        if (owner) {
            String r = FpAdminReceiver.completeSetup(this);
            refresh("Enrolled as device owner - setup completed automatically.\n" + r);
        } else {
            refresh(null);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        // Refresh owner state/button enablement when returning from settings
        // or a scanner session, without re-running completeSetup here.
        boolean owner = isDeviceOwner();
        go.setEnabled(owner);
        unenroll.setEnabled(owner);
    }

    private boolean isDeviceOwner() {
        try {
            DevicePolicyManager dpm =
                    (DevicePolicyManager) getSystemService(Context.DEVICE_POLICY_SERVICE);
            return dpm != null && dpm.isDeviceOwnerApp(getPackageName());
        } catch (Exception e) {
            return false;
        }
    }

    /** Confirm, then remove this app's device-owner rights (self-unenroll). */
    private void confirmUnenroll() {
        if (!isDeviceOwner()) {
            return;
        }
        new AlertDialog.Builder(this)
                .setTitle("Remove management enrollment?")
                .setMessage(
                        "This removes FlashPilot Setup's device-owner rights on this "
                                + "phone. Management is gone and it can no longer complete "
                                + "setup or enable ADB until it is enrolled again "
                                + "(setup-wizard QR). Your data is kept.")
                .setPositiveButton("Remove enrollment",
                        (dialog, which) -> unenrollNow())
                .setNegativeButton("Cancel", null)
                .show();
    }

    private void unenrollNow() {
        String r;
        try {
            DevicePolicyManager dpm =
                    (DevicePolicyManager) getSystemService(Context.DEVICE_POLICY_SERVICE);
            // Deprecated on newer APIs but still the supported self-removal
            // path for a device owner; it clears the owner without wiping.
            dpm.clearDeviceOwnerApp(getPackageName());
            r = "Device owner removed.";
        } catch (Exception e) {
            r = "Unenroll FAILED: " + e.getMessage();
        }
        refresh(r);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != REQ_SCAN_QR) {
            return;
        }
        if (resultCode == RESULT_OK && data != null) {
            String raw = data.getStringExtra(QrScanActivity.EXTRA_QR_PAYLOAD);
            QrPayload.Result parsed = QrPayload.parse(raw);
            StringBuilder sb = new StringBuilder();
            sb.append(parsed.describe());
            sb.append("\n\n");
            if (parsed.isValid()) {
                sb.append("This QR is a valid Android device-owner provisioning payload");
                if (parsed.dpcName != null && parsed.dpcName.contains("FlashPilot")) {
                    sb.append(" for FlashPilot DPC.");
                } else {
                    sb.append(" for ").append(parsed.dpcName).append(".");
                }
                sb.append("\nAndroid only accepts device-owner enrollment through this QR "
                        + "in the first-boot setup wizard (factory reset, then scan at the "
                        + "\"Set up your device\" / QR provisioning screen). Scanning it here "
                        + "validates the payload and shows what it will configure; it does not "
                        + "enroll this device.");
                if (!isDeviceOwner()) {
                    sb.append("\nThis device is NOT currently device owner.");
                }
            } else {
                sb.append("Fix the issues above (or generate a fresh QR from the "
                        + "FlashPilot QR generator) before using it in the setup wizard.");
            }
            scanResult.setText(sb.toString());
        } else {
            scanResult.setText("QR scan cancelled or no QR data returned.");
        }
    }

    private void refresh(String extra) {
        boolean owner = isDeviceOwner();
        go.setEnabled(owner);
        unenroll.setEnabled(owner);
        StringBuilder sb = new StringBuilder();
        sb.append("FlashPilot Setup\n");
        sb.append("Device owner: ").append(owner ? "YES" : "NO").append("\n\n");
        if (owner) {
            sb.append("Enrolled as device owner. Tap \"Complete setup (easy login)\" "
                    + "to re-apply provisioning settings (mark setup complete, enable ADB, "
                    + "hide setup wizards). \"Remove management enrollment\" un-enrolls "
                    + "this app as device owner (no data is wiped).");
        } else {
            sb.append("Not device owner. Android only grants device-owner rights when "
                    + "the provisioning QR is scanned in the first-boot setup wizard "
                    + "(Settings > System > Reset > Erase all data, then scan the QR at "
                    + "setup). \"Complete setup\" is disabled until this app is device owner.\n\n"
                    + "Use \"Scan provisioning QR\" to validate a provisioning QR payload "
                    + "and see what it will configure. Scanning inside this app cannot "
                    + "enroll the device.");
        }
        if (extra != null && !extra.isEmpty()) {
            sb.append("\n\n").append(extra);
        }
        status.setText(sb.toString());
    }
}
