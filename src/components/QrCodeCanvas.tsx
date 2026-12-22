import { useEffect, useRef, useState } from "react";
import QRCode from "qrcode";

interface QrCodeCanvasProps {
  value: string;
  size?: number;
}

export function QrCodeCanvas({ value, size = 208 }: QrCodeCanvasProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas || !value) return;
    let cancelled = false;
    setError(null);
    void QRCode.toCanvas(canvas, value, {
      width: size,
      margin: 4,
      errorCorrectionLevel: "M",
      color: {
        dark: "#000000",
        light: "#ffffff",
      },
    }).catch((err: unknown) => {
      if (!cancelled) {
        setError(err instanceof Error ? err.message : String(err));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [value, size]);

  if (error) {
    return (
      <div
        className="flex items-center justify-center rounded-xl border bg-white p-4 text-center text-[12px] text-rose-700"
        style={{ width: size + 24, height: size + 24 }}
      >
        二维码生成失败：{error}
      </div>
    );
  }

  return (
    <div className="inline-flex rounded-xl border border-slate-200 bg-white p-3 shadow-sm">
      <canvas
        ref={canvasRef}
        width={size}
        height={size}
        className="block"
        aria-label="Steam 扫码登录二维码"
      />
    </div>
  );
}
