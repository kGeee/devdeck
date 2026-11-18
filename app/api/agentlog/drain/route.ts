import { NextResponse } from "next/server";
import { drainState, startDrain } from "@/lib/agentlog/drain";

export const dynamic = "force-dynamic";

export async function GET() {
  return NextResponse.json(drainState());
}

export async function POST() {
  const started = await startDrain();
  if (!started) {
    return NextResponse.json({ error: "A drain is already running." }, { status: 409 });
  }
  return NextResponse.json(drainState());
}
