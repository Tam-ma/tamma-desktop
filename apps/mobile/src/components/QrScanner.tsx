import { CameraView, useCameraPermissions } from "expo-camera";
import { useRef } from "react";
import { StyleSheet, Text, View } from "react-native";

import { control } from "../a11y/controls";
import { Touchable } from "./Touchable";
import { tammaTheme } from "./theme";

/** Pairing QR scanner: reports the first scanned payload once, then closes. */
export function QrScanner({ onScanned, onClose }: { onScanned: (data: string) => void; onClose: () => void }) {
  const [permission, requestPermission] = useCameraPermissions();
  const done = useRef(false);
  const close = control("qr:close", "button", "Close scanner");
  if (!permission?.granted) {
    return (
      <View style={styles.root}>
        <Text style={styles.text}>The camera is only used to scan the pairing code shown by your workstation.</Text>
        <Touchable control={control("qr:permission", "button", "Allow camera for pairing")} onPress={() => void requestPermission()} variant="primary" />
        <Touchable control={close} onPress={onClose} />
      </View>
    );
  }
  return (
    <View style={styles.root}>
      <CameraView
        style={styles.camera}
        facing="back"
        barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
        onBarcodeScanned={(result) => {
          if (done.current) return;
          done.current = true;
          onScanned(result.data);
        }}
      />
      <Touchable control={close} onPress={onClose} />
    </View>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1, backgroundColor: tammaTheme.colors.background, padding: tammaTheme.spacing.lg, gap: tammaTheme.spacing.md, justifyContent: "center" },
  camera: { flex: 1, borderRadius: tammaTheme.radius.lg, overflow: "hidden" },
  text: { color: tammaTheme.colors.foreground, fontSize: tammaTheme.type.md },
});
