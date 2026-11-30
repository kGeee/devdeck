import type { Metadata, Viewport } from "next";
import { Geist, Geist_Mono } from "next/font/google";
import "./globals.css";
import ServiceWorkerRegistrar from "@/components/ServiceWorkerRegistrar";

// Same faces as the native app, so the two read as one product.
const geist = Geist({
  subsets: ["latin"],
  display: "swap",
  variable: "--font-geist",
});

// Paths, hashes, commands and counts.
const geistMono = Geist_Mono({
  subsets: ["latin"],
  display: "swap",
  variable: "--font-geist-mono",
});

export const metadata: Metadata = {
  title: "DevDeck — local project workspace",
  description:
    "Run, review and ship every local project: dev servers, git changes and GitHub pull requests in one place.",
  applicationName: "DevDeck",
  manifest: "/manifest.webmanifest",
  icons: {
    icon: [
      { url: "/icons/favicon-32.png", sizes: "32x32", type: "image/png" },
      { url: "/icons/icon.svg", type: "image/svg+xml" },
    ],
    apple: "/icons/apple-touch-icon.png",
  },
  appleWebApp: {
    capable: true,
    title: "DevDeck",
    // The UI is a near-black dark surface; a translucent bar would show the
    // page scrolling underneath it.
    statusBarStyle: "black-translucent",
  },
};

export const viewport: Viewport = {
  themeColor: "#0d0f12",
  // The app is a full-height workspace with its own scroll regions; letting the
  // page itself zoom or rubber-band fights the panes.
  width: "device-width",
  initialScale: 1,
  viewportFit: "cover",
};

export default function RootLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  return (
    <html lang="en" className={`${geist.variable} ${geistMono.variable}`}>
      <body
        className="min-h-dvh antialiased"
        style={{ fontFamily: "var(--font-sans)", fontSize: 14 }}
      >
        {children}
        <ServiceWorkerRegistrar />
      </body>
    </html>
  );
}
