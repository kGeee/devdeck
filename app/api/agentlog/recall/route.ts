import { NextRequest, NextResponse } from "next/server";
import { recallEntries } from "@/lib/agentlog/recall";

export const dynamic = "force-dynamic";

export async function GET(req: NextRequest) {
  const q = req.nextUrl.searchParams.get("q")?.trim();
  const project = req.nextUrl.searchParams.get("project");
  if (!q) return NextResponse.json({ hits: [], error: null });
  const result = await recallEntries(q, project || null);
  return NextResponse.json(result);
}
