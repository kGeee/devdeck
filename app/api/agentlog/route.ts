import { NextRequest, NextResponse } from "next/server";
import { getAgentLogStatus } from "@/lib/agentlog/status";

export const dynamic = "force-dynamic";

export async function GET(req: NextRequest) {
  const force = req.nextUrl.searchParams.get("force") === "1";
  const status = await getAgentLogStatus(force);
  return NextResponse.json(status);
}
