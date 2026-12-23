class Secret < Formula
  desc "Self-hosted AI agent harness"
  homepage "https://github.com/unsecretised/secret"
  url "https://github.com/unsecretised/secret/archive/refs/tags/v0.1.0.tar.gz"
  sha256 "0219ca21247b0cfd39e76c481a3038eadc13cfeaa0477326884daac81feb714b"
  head "https://github.com/unsecretised/secret.git", branch: "main"

  depends_on "rust" => :build
  depends_on :macos
  depends_on "pgvector"
  depends_on "postgresql@19"

  def install
    system "cargo", "install", *std_cargo_args(path: "crates/secret-cli")
    doc.install "docs/settings.md"
  end

  def caveats
    <<~EOS
      To set up Secret:
        brew services start postgresql@19
        secret onboard

      `secret onboard` can install the background service, so do not use
      `brew services` for Secret itself.

      After every `brew upgrade`, update the database and point the service
      at the new version:
        secret service stop
        secret migrate
        secret service install
      Use this instead of `secret update`, which Homebrew does not know about.

      To run code in sandboxes (Apple silicon, macOS 26 or newer):
        brew install container
        secret sandbox setup
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/secret --version")

    postgres = formula_opt_bin("postgresql@19")
    port = free_port
    system postgres/"initdb", "--auth=trust", "--username=postgres", "-D", testpath/"db"
    system postgres/"pg_ctl", "-D", testpath/"db", "-l", testpath/"log", "-w",
           "-o", "-p #{port} -c unix_socket_directories=''", "start"
    begin
      ENV["SECRET_CONFIG"] = testpath/"config.json"
      ENV["SECRET_MASTER_KEY_FILE"] = testpath/"key"
      ENV["SECRET_DATABASE_URL"] = "postgres://secret_app@localhost:#{port}/secret"
      ENV["SECRET_OWNER_DATABASE_URL"] = "postgres://secret_owner@localhost:#{port}/secret"
      system bin/"secret", "init-db", "--admin-url", "postgres://postgres@localhost:#{port}/postgres"
      assert_equal "0", shell_output("#{bin}/secret migrate --pending").strip
    ensure
      system postgres/"pg_ctl", "-D", testpath/"db", "-m", "immediate", "stop"
    end
  end
end
