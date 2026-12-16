defmodule RitaSdk.MixProject do
  use Mix.Project

  def project do
    [
      app: :rita_sdk,
      version: "0.13.0",
      elixir: "~> 1.14",
      elixirc_paths: ["lib", "conformance"],
      start_permanent: false,
      # No dependencies: the SDK builds and tests without Hex and without the network.
      deps: []
    ]
  end

  def application, do: [extra_applications: []]
end
