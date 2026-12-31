// ABOUTME: Tests Ansible browse-to-API route translation for hosted and proxy artifacts.
// ABOUTME: Ensures internal metadata cache paths are hidden while archives link to local APIs.
import { describe, expect, it } from "vitest";
import { createBrowseFileRoute } from "@/types/repositoryRoute";

describe("Ansible browse routes", () => {
  const base = "http://localhost:3000/repositories/s3/repo/";

  it("maps hosted collection and role archives to local API artifact routes", () => {
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "hosted" },
        "collections/acme/demo",
        "acme-demo-1.2.3.tar.gz",
      ),
    ).toBe(`${base}api/v3/collections/artifacts/acme/demo/1.2.3.tar.gz`);
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "hosted" },
        "roles/acme/demo",
        "1.2.3.tar.gz",
      ),
    ).toBe(`${base}api/v1/roles/artifacts/acme/demo/1.2.3.tar.gz`);
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "hosted" },
        "collections/acme/demo/revisions/abc123",
        "acme-demo-1.2.3.tar.gz",
      ),
    ).toBe(`${base}api/v3/collections/artifacts/acme/demo/1.2.3.tar.gz`);
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "hosted" },
        "roles/acme/demo/revisions/abc123",
        "1.2.3.tar.gz",
      ),
    ).toBe(`${base}api/v1/roles/artifacts/acme/demo/1.2.3.tar.gz`);
  });

  it("maps proxy cache archives and hides metadata cache files", () => {
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "proxy" },
        "ansible-proxy-cache/collections/acme/demo",
        "acme-demo-2.0.0.tar.gz",
      ),
    ).toBe(`${base}api/v3/collections/artifacts/acme/demo/2.0.0.tar.gz`);
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "proxy" },
        "ansible-proxy-cache/roles/acme/demo",
        "2.0.0.tar.gz",
      ),
    ).toBe(`${base}api/v1/roles/artifacts/acme/demo/2.0.0.tar.gz`);
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "proxy" },
        "ansible-proxy-cache/metadata",
        "abc123.json",
      ),
    ).toBeNull();
    expect(
      createBrowseFileRoute(
        { storage_name: "s3", name: "repo", repository_type: "ansible", repository_kind: "proxy" },
        "ansible-proxy-cache/collections/acme/demo",
        "unexpected.txt",
      ),
    ).toBeNull();
  });
});
