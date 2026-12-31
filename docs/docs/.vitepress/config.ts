// ABOUTME: Configures the Pkgly documentation site shell and global metadata.
// ABOUTME: Defines VitePress navigation, sidebars, and external project links.
import { defineConfig } from "vitepress";

export default defineConfig({
  lang: "en-US",
  title: "Pkgly",
  description: "A Fast Artifact Manager",
  head: [["link", { rel: "icon", href: "/favicon.svg", type: "image/svg+xml" }]],
  lastUpdated: true,
  themeConfig: {
    nav: [
      { text: "Home", link: "/", activeMatch: "^/$" },
      {
        text: "Administration",
        link: "/sysAdmin/",
        activeMatch: "^/(sysAdmin|knowledge)/",
      },
      {
        text: "Repository Types",
        link: "/repositoryTypes/",
        activeMatch: "^/repositoryTypes/",
      },
      {
        text: "Command Line Interface",
        link: "/cli/",
        activeMatch: "^/cli/",
      },
      {
        text: "SSO",
        link: "/sso/",
        activeMatch: "^/sso/",
      },
      {
        text: "Release Notes",
        link: "https://github.com/kshcherban/pkgly/releases",
      },
    ],
    socialLinks: [
      { icon: "github", link: "https://github.com/kshcherban/pkgly" },
    ],
    sidebar: {
      "/": generalInfo(),
      "/sysAdmin/": administrationBar(),
      "/knowledge/": administrationBar(),
      "/repositoryTypes/": repositoryTypesBar(),
      "/cli/": cliBar(),
      "/sso/": ssoBar(),
    },
  },
});

function generalInfo() {
  return [
    {
      text: "Pkgly",
      items: [
        { text: "What is Pkgly?", link: "/" },
        { text: "Quickstart", link: "/quickstart" },
        { text: "Features", link: "/features" },
        { text: "Command Line Interface", link: "/cli/" },
        { text: "Development", link: "/development" },
        { text: "Contributing", link: "/contributing" },
        { text: "CI Build Caching", link: "/ci" },
        { text: "Single Sign-On", link: "/sso/" },
      ],
    },
  ];
}

function ssoBar() {
  return [
    { text: "Single sign-on", link: "/sso/" },
    {
      text: "OAuth2 providers",
      items: [
        { text: "Google", link: "/sso/google" },
        { text: "Microsoft Entra ID", link: "/sso/microsoft" },
        { text: "Custom OpenID Connect", link: "/sso/generic-oidc" },
        { text: "Accounts and roles", link: "/sso/oauth-accounts" },
      ],
    },
    {
      text: "Upstream proxies",
      items: [
        { text: "Cloudflare Access", link: "/sso/cloudflare" },
        { text: "Google Workspace via OAuth2 Proxy", link: "/sso/google-workspace-proxy" },
        { text: "Proxy SSO settings", link: "/sso/proxy-sso" },
      ],
    },
  ];
}

function cliBar() {
  return [
    {
      text: "Pkgly CLI",
      items: [
        { text: "Overview", link: "/cli/" },
        { text: "MCP Server", link: "/cli/mcp" },
      ],
    },
  ];
}

function administrationBar() {
  return [
    {
      text: "Operating",
      items: [
        { text: "Installation and Configuration", link: "/sysAdmin/" },
        { text: "Quickstart", link: "/quickstart" },
        { text: "User Administration", link: "/sysAdmin/users" },
        { text: "Maintenance", link: "/sysAdmin/maintenance" },
        { text: "Configuring S3 Storage", link: "/sysAdmin/s3" },
        { text: "Retention Policies", link: "/sysAdmin/retention" },
      ],
    },
    {
      text: "Knowledge Base",
      items: [
        { text: "Architecture", link: "/knowledge/Architecture" },
        { text: "Frontend Design System", link: "/knowledge/frontend-design-system" },
        { text: "Search", link: "/knowledge/search" },
        { text: "Minimum Release Age", link: "/knowledge/minimum-release-age" },
      ],
    },
  ];
}

function repositoryTypesBar() {
  return [
    {
      text: "Docker",
      link: "/repositoryTypes/docker",
      items: [
        {
          text: "Quick Reference",
          link: "/repositoryTypes/docker/reference",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/docker/routes",
        },
        {
          text: "Standard",
          link: "/repositoryTypes/docker/standard",
        },
        {
          text: "Configs",
          link: "/repositoryTypes/docker/configs",
        },
      ],
    },
    {
      text: "Go",
      link: "/repositoryTypes/go",
      items: [
        {
          text: "Hosted Repositories",
          link: "/repositoryTypes/go/hosted",
        },
        {
          text: "Proxy Setup",
          link: "/repositoryTypes/go/proxy",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/go/routes",
        },
      ],
    },
    {
      text: "Helm",
      link: "/repositoryTypes/helm",
      items: [
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/helm/routes",
        },
      ],
    },
    {
      text: "Maven",
      link: "/repositoryTypes/maven",
      items: [
        {
          text: "Quick Reference",
          link: "/repositoryTypes/maven/reference",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/maven/routes",
        },
        {
          text: "Maven Standard",
          link: "/repositoryTypes/maven/standard",
        },
        {
          text: "Pkgly Deploy",
          link: "/repositoryTypes/maven/pkglyDeploy",
        },
        {
          text: "Configs",
          link: "/repositoryTypes/maven/configs",
        },
      ],
    },
    {
      text: "NPM",
      link: "/repositoryTypes/npm",
      items: [
        {
          text: "Quick Reference",
          link: "/repositoryTypes/npm/reference",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/npm/routes",
        },
        {
          text: "NPM Standard",
          link: "/repositoryTypes/npm/standard",
        },
        {
          text: "Configs",
          link: "/repositoryTypes/npm/configs",
        },
        {
          text: "Common Issues",
          link: "/repositoryTypes/npm/errors",
        },
        {
          text: "Virtual Repositories",
          link: "/repositoryTypes/npm/virtual",
        },
      ],
    },
    {
      text: "RubyGems",
      link: "/repositoryTypes/ruby",
      items: [
        {
          text: "Quick Reference",
          link: "/repositoryTypes/ruby/reference",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/ruby/routes",
        },
        {
          text: "RubyGems Standard",
          link: "/repositoryTypes/ruby/standard",
        },
        {
          text: "Configs",
          link: "/repositoryTypes/ruby/configs",
        },
        {
          text: "Common Issues",
          link: "/repositoryTypes/ruby/errors",
        },
      ],
    },
    {
      text: "PHP",
      link: "/repositoryTypes/php",
      items: [
        {
          text: "Quick Reference",
          link: "/repositoryTypes/php/reference",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/php/routes",
        },
      ],
    },
    {
      text: "Python",
      link: "/repositoryTypes/python",
      items: [
        {
          text: "Quick Reference",
          link: "/repositoryTypes/python/reference",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/python/routes",
        },
        {
          text: "Virtual Repositories",
          link: "/repositoryTypes/python/virtual",
        },
      ],
    },
    {
      text: "Cargo",
      link: "/repositoryTypes/cargo",
      items: [
        {
          text: "Overview",
          link: "/repositoryTypes/cargo/",
        },
      ],
    },
    {
      text: "Debian",
      link: "/repositoryTypes/deb/",
      items: [
        {
          text: "Overview",
          link: "/repositoryTypes/deb/",
        },
      ],
    },
    {
      text: "NuGet",
      link: "/repositoryTypes/nuget/",
      items: [
        {
          text: "Overview",
          link: "/repositoryTypes/nuget/",
        },
        {
          text: "Configs",
          link: "/repositoryTypes/nuget/configs",
        },
      ],
    },
    {
      text: "Terraform",
      link: "/repositoryTypes/terraform/",
      items: [
        {
          text: "Hosted Repositories",
          link: "/repositoryTypes/terraform/hosted",
        },
        {
          text: "Proxy Setup",
          link: "/repositoryTypes/terraform/proxy",
        },
        {
          text: "Troubleshooting",
          link: "/repositoryTypes/terraform/troubleshooting",
        },
      ],
    },
    {
      text: "Ansible Galaxy",
      link: "/repositoryTypes/ansible/",
      items: [
        {
          text: "Hosted Repositories",
          link: "/repositoryTypes/ansible/hosted",
        },
        {
          text: "Proxy Setup",
          link: "/repositoryTypes/ansible/proxy",
        },
        {
          text: "HTTP Routes",
          link: "/repositoryTypes/ansible/routes",
        },
      ],
    },
  ];
}
