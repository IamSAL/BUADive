pluginManagement {
    repositories {
        google {
            content {
                includeGroupByRegex("androidx.*|com\\.android.*|com\\.google.*")
            }
        }
        mavenCentral()
    }
}
dependencyResolutionManagement {
    repositoriesMode = RepositoriesMode.FAIL_ON_PROJECT_REPOS
    repositories {
        google {
            content {
                includeGroupByRegex("androidx.*|com\\.android.*|com\\.google.*")
            }
        }
        mavenCentral()
    }
}
rootProject.name = "BUA Dive"
include(":app")
