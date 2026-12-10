package com.devilunamoon.screenmirror.ui

import android.view.LayoutInflater
import android.view.ViewGroup
import androidx.recyclerview.widget.DiffUtil
import androidx.recyclerview.widget.ListAdapter
import androidx.recyclerview.widget.RecyclerView
import com.devilunamoon.screenmirror.databinding.ItemDiscoveredHostBinding
import com.devilunamoon.screenmirror.protocol.DiscoveredHost

class HostAdapter(
    private val onConnectClick: (DiscoveredHost) -> Unit
) : ListAdapter<DiscoveredHost, HostAdapter.HostViewHolder>(DiffCallback) {

    override fun onCreateViewHolder(parent: ViewGroup, viewType: Int): HostViewHolder {
        val binding = ItemDiscoveredHostBinding.inflate(
            LayoutInflater.from(parent.context),
            parent,
            false
        )
        return HostViewHolder(binding)
    }

    override fun onBindViewHolder(holder: HostViewHolder, position: Int) {
        holder.bind(getItem(position))
    }

    inner class HostViewHolder(
        private val binding: ItemDiscoveredHostBinding
    ) : RecyclerView.ViewHolder(binding.root) {

        fun bind(host: DiscoveredHost) {
            binding.txtHostName.text = host.name
            binding.txtHostMeta.text = "${host.ip}  •  PIN ${host.pin}"
            binding.btnHostConnect.setOnClickListener { onConnectClick(host) }
        }
    }

    private object DiffCallback : DiffUtil.ItemCallback<DiscoveredHost>() {
        override fun areItemsTheSame(oldItem: DiscoveredHost, newItem: DiscoveredHost): Boolean =
            oldItem.ip == newItem.ip

        override fun areContentsTheSame(oldItem: DiscoveredHost, newItem: DiscoveredHost): Boolean =
            oldItem.name == newItem.name && oldItem.pin == newItem.pin && oldItem.videoPort == newItem.videoPort
    }
}

