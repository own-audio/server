// SPDX-License-Identifier: AGPL-3.0-or-later
import { useState } from "react";
import { ArrowUpRight, Smartphone, X } from "lucide-react";
import { IconButton } from "../../components/ui";
import { useT } from "../../i18n";
import { useAuthStore } from "../../store/authStore";

const dismissKey = (userId: string) => `own-audio-android-test-dismissed.${userId}`;

function readDismissed(userId: string): boolean {
  try {
    return localStorage.getItem(dismissKey(userId)) === "1";
  } catch {
    return false;
  }
}

/* An invitation to test the Android apps. Only a build that names the page
   shows it, so a self-hosted console never does. Hiding it is remembered in
   this browser and nothing about it is sent anywhere. */
export function AndroidTestCard({ url = import.meta.env.VITE_ANDROID_TEST_URL }: { url?: string }) {
  const userId = useAuthStore((s) => s.user?.id);
  if (!url || !userId) return null;
  return <Card key={userId} url={url} userId={userId} />;
}

function Card({ url, userId }: { url: string; userId: string }) {
  const { t } = useT();
  const [dismissed, setDismissed] = useState(() => readDismissed(userId));
  if (dismissed) return null;

  function dismiss() {
    try {
      localStorage.setItem(dismissKey(userId), "1");
    } catch {
      // storage unavailable — it just comes back next visit
    }
    setDismissed(true);
  }

  return (
    <section className="mb-9 flex items-start gap-3 rounded-card border border-border bg-card p-4 sm:p-5" aria-labelledby="android-test">
      <Smartphone className="mt-0.5 h-5 w-5 shrink-0 text-accent" aria-hidden="true" />
      <div className="min-w-0 flex-1">
        <h2 id="android-test" className="text-sm font-semibold">{t("home.androidTest.title")}</h2>
        <p className="mt-0.5 text-sm text-muted">{t("home.androidTest.description")}</p>
        <a
          href={url}
          target="_blank"
          rel="noopener noreferrer"
          className="mt-2 inline-flex items-center gap-1 text-sm font-medium text-accent hover:underline"
        >
          {t("home.androidTest.link")}
          <ArrowUpRight className="h-4 w-4" aria-hidden="true" />
        </a>
      </div>
      <IconButton label={t("home.androidTest.hide")} size="sm" onClick={dismiss} className="-mr-1 -mt-1 text-muted">
        <X className="h-4 w-4" />
      </IconButton>
    </section>
  );
}
