// SPDX-License-Identifier: AGPL-3.0-or-later
// Episode summaries and questions (hosted edition; `features.summaries`), on /api/v2/summaries.
import api, { apiBaseUrl } from "./client";

/** The v2 API beside v1: same origin, same session. */
const v2 = { baseURL: apiBaseUrl.replace(/\/api\/v1\/?$/, "/api/v2") };

export type SummaryLength = "short" | "medium" | "long";

export interface EpisodeSummary {
  episode_id: string;
  language: string;
  length: SummaryLength;
  text: string;
  charged_micro: number;
  created_at: string;
}

export interface AskTurn {
  question: string;
  answer: string;
}

/** A kept turn: the caller's own, with the price the family paid for the answer. */
export interface AskedTurn extends AskTurn {
  id: string;
  charged_micro: number;
  created_at: string;
}

/** The caller's questions about this episode and their answers, oldest first. */
export async function listQuestions(episodeId: string): Promise<AskedTurn[]> {
  const { data } = await api.get<{ items: AskedTurn[] }>(`/summaries/episodes/${episodeId}/questions`, v2);
  return data.items;
}

/** Clears the caller's conversation about this episode. */
export async function clearQuestions(episodeId: string): Promise<void> {
  await api.delete(`/summaries/episodes/${episodeId}/questions`, v2);
}

/** The household's summary in this language and length, or null when none has been made. */
export async function getSummary(episodeId: string, language: string, length: SummaryLength): Promise<EpisodeSummary | null> {
  try {
    const { data } = await api.get<EpisodeSummary>(`/summaries/episodes/${episodeId}/summary`, { ...v2, params: { language, length } });
    return data;
  } catch (err) {
    if ((err as { response?: { status?: number } })?.response?.status === 404) return null;
    throw err;
  }
}

/** The languages a summary can be written in, as the server knows them. */
export const SUMMARY_LANGUAGES = ["cs", "en", "sk", "de", "pl", "hu", "fr", "es", "it"] as const;

/** Every summary the household has of this episode, newest first; none from a server without
 *  the list (before December 2026). */
export async function listSummaries(episodeId: string): Promise<EpisodeSummary[]> {
  try {
    const { data } = await api.get<EpisodeSummary[]>(`/summaries/episodes/${episodeId}/summaries`, v2);
    return data;
  } catch (err) {
    if ((err as { response?: { status?: number } })?.response?.status === 404) return [];
    throw err;
  }
}

/** Made now and paid from the family's credit, or the one already made. */
export async function createSummary(episodeId: string, language: string, length: SummaryLength): Promise<EpisodeSummary> {
  const { data } = await api.post<EpisodeSummary>(`/summaries/episodes/${episodeId}/summary`, { language, length }, v2);
  return data;
}

/** An answer from the transcript, paid and kept; the server adds the earlier turns itself. */
export async function askEpisode(episodeId: string, question: string): Promise<AskedTurn> {
  const { data } = await api.post<AskedTurn>(`/summaries/episodes/${episodeId}/ask`, { question }, v2);
  return data;
}
