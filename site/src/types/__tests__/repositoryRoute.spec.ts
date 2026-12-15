import { describe, expect, it } from "vitest";

import { createBrowseFileRoute, createRepositoryRoute } from "@/types/repositoryRoute";

describe("repositoryRoute", () => {
  it("keeps direct repository routes unchanged", () => {
    expect(
      createRepositoryRoute(
        {
          storage_name: "local",
          name: "dockerhub",
        },
        "v2/postgres/manifests/18",
      ),
    ).toBe("http://localhost:3000/repositories/local/dockerhub/v2/postgres/manifests/18");
  });

  it("translates Docker browse paths to manifest download routes", () => {
    expect(
      createBrowseFileRoute(
        {
          storage_name: "local",
          name: "dockerhub",
          repository_type: "docker",
        },
        "local/dockerhub/postgres",
        "18",
      ),
    ).toBe("http://localhost:3000/repositories/local/dockerhub/v2/postgres/manifests/18");
  });

  it("returns null for Docker tag metadata files", () => {
    expect(
      createBrowseFileRoute(
        {
          storage_name: "local",
          name: "dockerhub",
          repository_type: "docker",
        },
        "local/dockerhub/postgres",
        "18.nr-docker-tagmeta",
      ),
    ).toBeNull();
  });

  it.each([
    ["npm", null, "@org/demo/1.0.0", "demo-1.0.0.tgz", "@org/demo/-/demo-1.0.0.tgz"],
    ["npm", "proxy", "@org/demo/-", "demo-1.0.0.tgz", "@org/demo/-/demo-1.0.0.tgz"],
    ["npm", "hosted", "/demo/1.0.0-beta.1/", "demo-1.0.0-beta.1.tgz", "demo/-/demo-1.0.0-beta.1.tgz"],
    ["npm", "hosted", "packages/1.0.0", "packages-1.0.0.tgz", "packages/-/packages-1.0.0.tgz"],
    ["npm", "proxy", "packages/@org/demo", "demo-1.0.0.tgz", "packages/@org/demo/demo-1.0.0.tgz"],
    ["npm", "proxy", "metadata-v2/packages/demo", "document.json", null],
    ["npm", "hosted", "demo/1.0.0", "demo-2.0.0.tgz", null],
    ["npm", "hosted", "demo/1.0.0", "internal.json", null],
    ["cargo", "hosted", "crates/demo/1.0.0", "demo-1.0.0.crate", "api/v1/crates/demo/1.0.0/download"],
    ["cargo", "hosted", "crates/demo/1.0.0/extra", "demo-1.0.0.crate", null],
    ["cargo", "hosted", "index/de/mo", "demo", "index/de/mo/demo"],
    ["go", "proxy", "go-proxy-cache/example.org/demo/@v", "v1.0.0.zip", "example.org/demo/@v/v1.0.0.zip"],
    ["go", "proxy", "go-proxy-cache/zip:example.org", "demo:v1.0.0", null],
    ["go", "hosted", "example.org/demo/@v", "v1.0.0.zip", "example.org/demo/@v/v1.0.0.zip"],
    ["python", "hosted", "demo/1", "demo.whl", "demo/1/demo.whl"],
    ["nuget", "hosted", "v3/flatcontainer/demo/1", "demo.1.nupkg", "v3/flatcontainer/demo/1/demo.1.nupkg"],
  ] as const)("routes %s %s %s/%s", (repository_type, repository_kind, path, file, expected) => {
    const repository = { storage_name: "s3", name: "repo", repository_type, repository_kind };
    expect(createBrowseFileRoute(repository, path, file)).toBe(
      expected === null ? null : `http://localhost:3000/repositories/s3/repo/${expected}`,
    );
  });

  it("passes through non-Docker browse paths", () => {
    expect(
      createBrowseFileRoute(
        {
          storage_name: "local",
          name: "npmjs",
          repository_type: "npm",
        },
        "packages/demo",
        "demo-1.0.0.tgz",
      ),
    ).toBe("http://localhost:3000/repositories/local/npmjs/packages/demo/demo-1.0.0.tgz");
  });
});
