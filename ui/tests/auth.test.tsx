// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "../src/App";

function renderApp() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <App />
    </QueryClientProvider>,
  );
}

describe("OIDC auth UI", () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("shows sign-in view with provider links when /auth/me returns 401", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation((input) => {
      const url = typeof input === "string" ? input : input instanceof Request ? input.url : String(input);
      if (url === "/auth/me") {
        return Promise.resolve(new Response(JSON.stringify({ error: "authentication required" }), { status: 401 }));
      }
      if (url === "/auth/providers") {
        return Promise.resolve(
          new Response(JSON.stringify({ enabled: true, providers: ["google", "github"] }), { status: 200 }),
        );
      }
      return Promise.resolve(new Response(JSON.stringify({ error: "authentication required" }), { status: 401 }));
    });

    renderApp();

    expect(await screen.findByText("Sign in to wrq")).toBeTruthy();
    const google = screen.getByRole("link", { name: "Sign in with google" });
    const github = screen.getByRole("link", { name: "Sign in with github" });
    expect(google.getAttribute("href")).toBe("/auth/login?provider=google");
    expect(github.getAttribute("href")).toBe("/auth/login?provider=github");
  });

  it("shows sign-out button when authenticated with OIDC enabled and calls POST /auth/logout", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => {
      const url = typeof input === "string" ? input : input instanceof Request ? input.url : String(input);
      if (url === "/auth/me") {
        return Promise.resolve(
          new Response(
            JSON.stringify({ enabled: true, authenticated: true, sub: "u1", email: "alice@example.com", provider: "google" }),
            { status: 200 },
          ),
        );
      }
      if (url === "/auth/logout" && init?.method === "POST") {
        return Promise.resolve(new Response(JSON.stringify({ ok: true }), { status: 200 }));
      }
      if (url.startsWith("/api/v1/jobs")) return Promise.resolve(new Response(JSON.stringify([]), { status: 200 }));
      if (url === "/api/v1/status") return Promise.resolve(new Response(JSON.stringify({ recovering: null }), { status: 200 }));
      if (url === "/api/v1/hosts") return Promise.resolve(new Response(JSON.stringify([]), { status: 200 }));
      return Promise.resolve(new Response(JSON.stringify({}), { status: 200 }));
    });

    renderApp();

    const logoutBtn = await screen.findByTitle("Sign out (alice@example.com)");
    fireEvent.click(logoutBtn);

    await waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledWith("/auth/logout", { method: "POST" });
    });
  });
});
